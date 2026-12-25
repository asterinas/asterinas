// SPDX-License-Identifier: MPL-2.0

use core::{
    borrow::Borrow,
    ops::Deref,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

use atomic_integer_wrapper::define_atomic_version_of_integer_like_type;
use ostd::{
    impl_untyped_frame_meta_for,
    mm::{Frame, HasPaddr, VmIoFill, frame::linked_list::Link},
    sync::WaitQueue,
};

use super::Vmo;
use crate::prelude::*;

bitflags! {
    /// The state and auxiliary flags of a cached page.
    ///
    /// `INITIALIZED`, `DIRTY`, `MANAGED_DIRTY`, and `EVICTED` encode the page state.
    /// [`LockedCachePage`] holds the page lock (`LOCKED`) during state transitions.
    ///
    /// | State         | `INITIALIZED` | `DIRTY` | `MANAGED_DIRTY` | `EVICTED` |
    /// |---------------|---------------|---------|-----------------|-----------|
    /// | Uninitialized | Clear         | Clear   | Clear           | Clear     |
    /// | Up to date    | Set           | Clear   | Clear           | Clear     |
    /// | Dirty         | Set           | Set     | Clear           | Clear     |
    /// | Managed dirty | Set           | Clear   | Set             | Clear     |
    /// | Evicted       | Unchanged     | Clear   | Clear           | Set       |
    ///
    /// Setting either dirty flag clears the other in the same atomic update.
    /// Both dirty states prevent reclaim. Only `DIRTY` allows ordinary writeback.
    ///
    /// Eviction is terminal and preserves `INITIALIZED` so existing readers
    /// can continue to read initialized pages.
    ///
    /// `LOCKED`, `REFERENCED`, and `CANCELLED` can be set in any state.
    /// `WRITEBACK` requires `INITIALIZED` and can remain set if the page
    /// becomes dirty again or is evicted before I/O completes.
    ///
    /// [`CachePageExt::state`] returns an atomic snapshot without taking
    /// the page lock.
    /// The state can change immediately after the read.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct PageFlags: u32 {
        /// The contents can be read, including after detachment.
        ///
        /// Once set at allocation or under the page lock, it stays set.
        const INITIALIZED = 1 << 0;

        /// Modified contents need writeback.
        ///
        /// Set and cleared under the page lock to serialize dirty-state changes
        /// with writeback preparation and discard.
        const DIRTY       = 1 << 1;

        /// The page is detached or being detached.
        ///
        /// Set permanently under the page lock once both dirty flags are clear.
        const EVICTED     = 1 << 2;

        /// A mutex bit for exclusive page-state transitions.
        const LOCKED      = 1 << 3;

        /// The page's contents are in flight to storage.
        ///
        /// Set and checked under the page lock to serialize writeback submissions.
        /// Cleared without the lock to allow waiting while holding the page lock.
        const WRITEBACK   = 1 << 4;

        /// A relaxed second-chance hint set by cache accesses.
        ///
        /// Set and checked without the page lock.
        const REFERENCED  = 1 << 5;

        /// Reclaim tracking has ended permanently, even while isolated.
        ///
        /// Set and checked without the page lock.
        const CANCELLED   = 1 << 6;

        /// The cache owner controls writeback of the modified contents.
        ///
        /// Ordinary writeback skips the page. The owner can write it back
        /// directly or mark it `DIRTY` for ordinary writeback.
        ///
        /// A managed dirty page **should not** be mapped. Otherwise, a shared
        /// mapping could remain writable after this flag is set,
        /// allowing writes to bypass the owner's synchronization.
        const MANAGED_DIRTY = 1 << 7;

        // Page-state updates must preserve the owner's bits.
        const _ = OwnerFlags::all().into_page_flags().bits();
    }
}

bitflags! {
    /// Per-page flags defined by the cache owner.
    ///
    /// Each page starts with empty flags. Only a [`LockedCachePage`] can access
    /// them. The owner assigns their meaning and invalidates them as needed,
    /// including when it changes the page contents.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct OwnerFlags: u8 {
        const _ = !0;
    }
}

impl OwnerFlags {
    // Reserve the high byte of the existing atomic word for the owner.
    const SHIFT: u32 = u32::BITS - u8::BITS;

    /// Returns a [`PageFlags`] mask with the owner flags in the high byte.
    ///
    /// All other bits are zero so callers can set or clear the owner flags
    /// without changing the page state.
    const fn into_page_flags(self) -> PageFlags {
        PageFlags::from_bits_retain((self.bits() as u32) << Self::SHIFT)
    }
}

impl From<PageFlags> for u32 {
    fn from(flags: PageFlags) -> Self {
        flags.bits()
    }
}

impl From<u32> for PageFlags {
    fn from(bits: u32) -> Self {
        Self::from_bits_retain(bits)
    }
}

define_atomic_version_of_integer_like_type!(PageFlags, {
    #[derive(Debug)]
    struct AtomicPageFlags(AtomicU32);
});

impl AtomicPageFlags {
    fn fetch_insert(&self, flags: PageFlags, order: Ordering) -> PageFlags {
        self.0.fetch_or(flags.bits(), order).into()
    }

    fn fetch_remove(&self, flags: PageFlags, order: Ordering) -> PageFlags {
        self.0.fetch_and(!flags.bits(), order).into()
    }
}

impl PageFlags {
    /// Checks if the page is uninitialized.
    pub(crate) fn is_uninit(self) -> bool {
        !self.contains(Self::INITIALIZED)
    }

    /// Checks if the page is initialized, clean, and not evicted.
    pub(super) fn is_up_to_date(self) -> bool {
        self.contains(Self::INITIALIZED)
            && !self.intersects(Self::DIRTY | Self::MANAGED_DIRTY | Self::EVICTED)
    }

    /// Checks if the page needs ordinary writeback.
    pub(super) fn is_dirty(self) -> bool {
        self.contains(Self::DIRTY)
    }

    /// Checks if the owner is withholding this page from ordinary writeback.
    pub(crate) fn is_managed_dirty(self) -> bool {
        self.contains(Self::MANAGED_DIRTY)
    }

    /// Checks if the page is evicted.
    pub(super) fn is_evicted(self) -> bool {
        self.contains(Self::EVICTED)
    }
}

/// A page in the page cache.
pub(crate) type CachePage = Frame<Link<CachePageMeta>>;

/// Metadata for a page in the page cache.
#[derive(Debug)]
pub(crate) struct CachePageMeta {
    /// A weak reference to the owning VMO for locating and reclaiming this page.
    owner: Weak<Vmo>,
    /// The immutable index of this page in the owning VMO, measured in pages.
    index: usize,
    /// The atomic page state, synchronization bits, and reclaim hints.
    flags: AtomicPageFlags,
    /// Whether accessing this page should continue readahead.
    readahead_marker: AtomicBool,
}

impl CachePageMeta {
    pub(super) fn new(owner: Weak<Vmo>, index: usize, flags: PageFlags) -> Self {
        Self {
            owner,
            index,
            flags: AtomicPageFlags::new(flags),
            readahead_marker: AtomicBool::new(false),
        }
    }

    /// Returns the weak owner without extending the lifetime of its contents.
    pub(crate) fn owner(&self) -> &Weak<Vmo> {
        &self.owner
    }

    /// Returns the immutable page index within the owner.
    pub(crate) fn index(&self) -> usize {
        self.index
    }

    /// Records a cache access without taking the reclaim queue lock.
    pub(super) fn mark_referenced(&self) {
        self.flags
            .fetch_insert(PageFlags::REFERENCED, Ordering::Relaxed);
    }

    /// Consumes the second-chance hint for an eligible, unmapped page.
    pub(super) fn take_referenced(&self) -> bool {
        self.flags
            .fetch_remove(PageFlags::REFERENCED, Ordering::Relaxed)
            .contains(PageFlags::REFERENCED)
    }

    /// Ends reclaim tracking, including while the page is isolated by a scanner.
    ///
    /// The reclaim queue lock must serialize this with publication and return.
    pub(super) fn cancel_reclaim(&self) {
        self.flags
            .fetch_insert(PageFlags::CANCELLED, Ordering::Relaxed);
    }

    /// Checks whether reclaim tracking has ended.
    pub(super) fn is_cancelled(&self) -> bool {
        self.flags
            .load(Ordering::Relaxed)
            .contains(PageFlags::CANCELLED)
    }
}

impl_untyped_frame_meta_for!(CachePageMeta);

/// Convenience operations on a [`CachePage`] handle.
///
/// Implemented for every [`CachePage`], this gives access to the page lock,
/// the per-page wait queue, and lifecycle helpers used during page commit.
pub(crate) trait CachePageExt: Sized {
    /// Gets the metadata associated with the cache page.
    fn metadata(&self) -> &CachePageMeta;

    /// Gets the wait queue associated with the cache page.
    fn wait_queue(&self) -> &'static WaitQueue;

    /// Tries to lock the cache page.
    fn try_lock(self) -> Option<LockedCachePage>;

    /// Tries to lock the cache page by reference.
    fn try_lock_guard(&self) -> Option<LockedCachePageGuard<'_>>;

    /// Locks the cache page, blocking until the lock is acquired.
    ///
    /// This method may block. It must not be called while holding a spinlock or
    /// with interrupts disabled.
    fn lock(self) -> LockedCachePage;

    /// Locks the cache page by reference, blocking until the lock is acquired.
    ///
    /// This method may block. It must not be called while holding a spinlock or
    /// with interrupts disabled.
    fn lock_guard(&self) -> LockedCachePageGuard<'_>;

    /// Initializes the page if needed, or returns `false` if detached before initialization.
    ///
    /// This method may block while waiting for another initializer. It must not
    /// be called while holding a spinlock or with interrupts disabled.
    fn ensure_init(&self, init_fn: impl FnOnce(LockedCachePage) -> Result<()>) -> Result<bool>;

    /// Clears writeback state for a page whose writeback has completed or was canceled.
    ///
    /// Callers must invoke this method only to finish a writeback operation
    /// previously started with [`LockedCachePage::start_writeback`], either
    /// from its completion callback or while handling submission failure.
    fn clear_writing_back(&self) {
        self.metadata()
            .flags
            .fetch_remove(PageFlags::WRITEBACK, Ordering::Release);
        self.wait_queue().wake_all();
    }

    /// Returns the state of the cache page.
    fn state(&self) -> PageFlags {
        self.metadata().flags.load(Ordering::Acquire)
    }

    /// Returns whether an access to this page should continue readahead.
    fn has_readahead_marker(&self) -> bool {
        self.metadata().readahead_marker.load(Ordering::Relaxed)
    }

    /// Consumes the readahead marker unless the page is being written back.
    ///
    /// Returns whether a marker was consumed.
    fn take_readahead_marker(&self) -> bool {
        if self.state().contains(PageFlags::WRITEBACK) {
            return false;
        }
        self.metadata()
            .readahead_marker
            .swap(false, Ordering::Relaxed)
    }
}

impl CachePageExt for CachePage {
    fn metadata(&self) -> &CachePageMeta {
        self.meta()
    }

    fn wait_queue(&self) -> &'static WaitQueue {
        const PAGE_SHIFT: u32 = PAGE_SIZE.trailing_zeros();
        const PAGE_WAIT_QUEUE_MASK: usize = 0xff;
        const PAGE_WAIT_QUEUE_NUM: usize = PAGE_WAIT_QUEUE_MASK + 1;

        /// Global array of wait queues for page cache operations.
        ///
        /// Each wait queue in this array handles wait/wake operations for a subset of cache pages.
        /// The queue for a specific page is selected using: `PAGE_WAIT_QUEUES[page.paddr() & PAGE_WAIT_QUEUE_MASK]`.
        ///
        /// This approach avoids the overhead of per-page wait queues while still providing
        /// reasonable concurrency through hashing.
        static PAGE_WAIT_QUEUES: [WaitQueue; PAGE_WAIT_QUEUE_NUM] =
            [const { WaitQueue::new() }; PAGE_WAIT_QUEUE_NUM];

        &PAGE_WAIT_QUEUES[(self.paddr() >> PAGE_SHIFT) & PAGE_WAIT_QUEUE_MASK]
    }

    fn try_lock(self) -> Option<LockedCachePage> {
        try_lock_page(&self).map(|wait_queue| LockedCachePage::new(self, wait_queue))
    }

    fn try_lock_guard(&self) -> Option<LockedCachePageGuard<'_>> {
        try_lock_page(self).map(|wait_queue| LockedCachePage::new(self, wait_queue))
    }

    fn lock(self) -> LockedCachePage {
        let wait_queue = lock_page(&self);
        LockedCachePage::new(self, wait_queue)
    }

    fn lock_guard(&self) -> LockedCachePageGuard<'_> {
        if let Some(locked_page) = self.try_lock_guard() {
            return locked_page;
        }

        let wait_queue = lock_page(self);
        LockedCachePage::new(self, wait_queue)
    }

    fn ensure_init(&self, init_fn: impl FnOnce(LockedCachePage) -> Result<()>) -> Result<bool> {
        // An initialized detached page remains valid for existing readers.
        if !self.state().is_uninit() {
            return Ok(true);
        }

        let locked_page = self.lock_guard();
        // Check again after acquiring the lock to avoid duplicate initialization.
        if !locked_page.state().is_uninit() {
            return Ok(true);
        }
        if locked_page.state().is_evicted() {
            return Ok(false);
        }

        init_fn(locked_page.into_owned())?;
        Ok(true)
    }
}

/// A locked cache page that owns its page handle by default.
///
/// The lock serializes initialization, dirty-state changes, writeback
/// submission, and eviction of backed pages. It does not wait for in-flight
/// writeback or prevent truncation and discard from removing the page.
///
/// Use [`LockedCachePageGuard`] when the lock should borrow an existing
/// [`CachePage`] instead of taking ownership of it.
pub(crate) struct LockedCachePage<PageRef: Borrow<CachePage> = CachePage> {
    page: Option<PageRef>,
    wait_queue: &'static WaitQueue,
    writeback: Option<WritebackStage>,
}

#[derive(Clone, Copy)]
enum WritebackStage {
    Prepared,
    Submitting,
}

/// A borrowed guard for a locked cache page.
pub(crate) type LockedCachePageGuard<'a> = LockedCachePage<&'a CachePage>;

impl<PageRef: Borrow<CachePage>> Debug for LockedCachePage<PageRef> {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.debug_struct("LockedCachePage")
            .field("page", &self.page.as_ref().map(|page| page.borrow()))
            .finish()
    }
}

impl<PageRef: Borrow<CachePage>> LockedCachePage<PageRef> {
    fn new(page: PageRef, wait_queue: &'static WaitQueue) -> Self {
        Self {
            page: Some(page),
            wait_queue,
            writeback: None,
        }
    }

    fn page(&self) -> &CachePage {
        self.page.as_ref().expect("page already taken").borrow()
    }

    /// Returns the owner's flags for this page.
    pub(crate) fn owner_flags(&self) -> OwnerFlags {
        let flags = self.metadata().flags.load(Ordering::Relaxed);
        OwnerFlags::from_bits_retain((flags.bits() >> OwnerFlags::SHIFT) as u8)
    }

    /// Sets the specified owner flags.
    pub(crate) fn insert_owner_flags(&self, flags: OwnerFlags) {
        self.metadata()
            .flags
            .fetch_insert(flags.into_page_flags(), Ordering::Relaxed);
    }

    /// Clears the specified owner flags.
    pub(crate) fn remove_owner_flags(&self, flags: OwnerFlags) {
        self.metadata()
            .flags
            .fetch_remove(flags.into_page_flags(), Ordering::Relaxed);
    }

    /// Returns whether a backed page is still attached to its original cache.
    ///
    /// Use this after re-locking a retained frame, for example during a
    /// shared write fault. A positive result holds until unlock only if the
    /// caller keeps the owner alive and excludes truncation and discard.
    /// Anonymous pages do not track cancellation.
    pub(crate) fn is_attached(&self) -> bool {
        !self
            .state()
            .intersects(PageFlags::EVICTED | PageFlags::CANCELLED)
    }

    /// Marks the page's contents as initialized and readable.
    ///
    /// The page retains its current dirty state.
    pub(crate) fn set_initialized(&self) {
        self.metadata()
            .flags
            .fetch_insert(PageFlags::INITIALIZED, Ordering::Release);
    }

    /// Initializes the entire page with zeros without marking it dirty.
    pub(crate) fn init_zeroed(&self) {
        debug_assert!(self.state().is_uninit());
        self.fill_zeros(0, PAGE_SIZE).unwrap();
        self.set_initialized();
    }

    /// Clears the page's dirty flag.
    ///
    /// The caller must ensure modified contents are retained for writeback
    /// or may be discarded.
    pub(super) fn clear_dirty(&self) {
        self.metadata()
            .flags
            .fetch_remove(PageFlags::DIRTY, Ordering::Release);
    }

    /// Marks the page as dirty.
    ///
    /// This indicates that the page has been modified and needs to be
    /// written back to disk eventually.
    pub(crate) fn set_dirty(&self) {
        self.metadata()
            .flags
            .update(Ordering::Release, Ordering::Relaxed, |flags| {
                (flags | PageFlags::INITIALIZED | PageFlags::DIRTY) - PageFlags::MANAGED_DIRTY
            });
    }

    /// Marks a page initialized and dirty under the owner's control.
    ///
    /// The owner takes responsibility for any pending ordinary writeback.
    /// Use [`Self::set_dirty`] to return it to the page cache or
    /// [`Self::clear_managed_dirty`] when no further write is needed.
    pub(crate) fn set_managed_dirty(&self) {
        self.metadata()
            .flags
            .update(Ordering::Release, Ordering::Relaxed, |flags| {
                (flags | PageFlags::INITIALIZED | PageFlags::MANAGED_DIRTY) - PageFlags::DIRTY
            });
    }

    /// Marks a managed dirty page clean.
    ///
    /// Use this after the owner has persisted the contents or cancelled
    /// an edit that left a previously clean page unchanged.
    pub(crate) fn clear_managed_dirty(&self) {
        self.metadata()
            .flags
            .fetch_remove(PageFlags::MANAGED_DIRTY, Ordering::Release);
    }

    /// Marks the page as evicted.
    ///
    /// This indicates that the page has been evicted and is no longer
    /// associated with the page cache.
    /// The page must not be dirty. Callers discarding modified contents must
    /// clear the dirty flag first.
    /// Initialization state is preserved, and existing writeback must still
    /// be waited on.
    pub(super) fn set_evicted(&self) {
        debug_assert!(
            !self
                .state()
                .intersects(PageFlags::DIRTY | PageFlags::MANAGED_DIRTY)
        );
        self.metadata()
            .flags
            .fetch_insert(PageFlags::EVICTED, Ordering::Release);
    }

    /// Clears dirty while retaining responsibility for unsubmitted data.
    ///
    /// Dropping this guard restores dirty unless submission has been accepted
    /// with [`Self::finish_writeback_submission`].
    pub(super) fn prepare_writeback(&mut self) {
        debug_assert!(self.writeback.is_none());
        self.writeback = Some(WritebackStage::Prepared);
        self.clear_dirty();
    }

    /// Starts a new writeback while retaining the page lock until acceptance.
    ///
    /// If submission is rejected, dropping this guard restores dirty and clears
    /// the new writeback flag. An older writeback is waited on first so that
    /// rollback cannot clear another operation's flag.
    pub(crate) fn start_writeback(&mut self) {
        self.wait_until_finish_writing_back();
        self.writeback = Some(WritebackStage::Submitting);
        self.metadata()
            .flags
            .update(Ordering::Release, Ordering::Relaxed, |flags| {
                (flags | PageFlags::WRITEBACK) - PageFlags::DIRTY
            });
    }

    /// Restores the pending writeback responsibility before releasing the lock.
    fn rollback_writeback(&self) {
        if let Some(stage) = self.writeback {
            // Managed pages stay with their owner for retry.
            if !self.state().is_managed_dirty() {
                self.set_dirty();
            }
            if matches!(stage, WritebackStage::Submitting) {
                self.clear_writing_back();
            }
        }
    }

    /// Waits until the page finishes writing back to storage.
    ///
    /// This function will wait on the same wait queue used for locking the page.
    pub(crate) fn wait_until_finish_writing_back(&self) {
        self.wait_queue
            .wait_until(|| (!self.is_writing_back()).then_some(()));
    }

    /// Checks if the page is currently being written back to storage.
    pub(super) fn is_writing_back(&self) -> bool {
        self.state().contains(PageFlags::WRITEBACK)
    }

    /// Marks this page to trigger the next readahead window.
    pub(super) fn set_readahead_marker(&self) {
        self.metadata()
            .readahead_marker
            .store(true, Ordering::Relaxed);
    }
}

impl LockedCachePage<CachePage> {
    /// Unlocks the page and returns the underlying cache page.
    pub(crate) fn unlock(mut self) -> CachePage {
        let page = self.page.take().expect("page already taken");
        unlock_page(&page, self.wait_queue);
        page
    }

    /// Transfers writeback responsibility to an accepted request and unlocks.
    ///
    /// The request's completion callback now owns clearing the writeback flag.
    pub(crate) fn finish_writeback_submission(mut self) {
        debug_assert!(matches!(self.writeback, Some(WritebackStage::Submitting)));
        self.writeback = None;
        // `Drop` releases the page lock after the callback takes responsibility
        // for clearing the writeback flag.
    }

    /// Transfers ownership of the locked page to a new guard.
    ///
    /// This method leaves this guard inert so it will not unlock the page when dropped.
    pub(super) fn detach(&mut self) -> LockedCachePage {
        let page = self.page.take().expect("page already detached");
        let mut guard = LockedCachePage::new(page, self.wait_queue);
        guard.writeback = self.writeback.take();
        guard
    }
}

impl LockedCachePage<&CachePage> {
    /// Converts a borrowed locked page into an owned locked page.
    pub(super) fn into_owned(mut self) -> LockedCachePage {
        let page = self.page.take().expect("page already taken").clone();
        let mut guard = LockedCachePage::new(page, self.wait_queue);
        guard.writeback = self.writeback.take();
        guard
    }
}

impl<PageRef: Borrow<CachePage>> Deref for LockedCachePage<PageRef> {
    type Target = CachePage;

    fn deref(&self) -> &Self::Target {
        self.page()
    }
}

impl<PageRef: Borrow<CachePage>> Drop for LockedCachePage<PageRef> {
    fn drop(&mut self) {
        if let Some(page) = &self.page {
            self.rollback_writeback();
            unlock_page(page.borrow(), self.wait_queue);
        }
    }
}

fn unlock_page(page: &CachePage, wait_queue: &'static WaitQueue) {
    page.metadata()
        .flags
        .fetch_remove(PageFlags::LOCKED, Ordering::Release);
    wait_queue.wake_all();
}

fn try_lock_page(page: &CachePage) -> Option<&'static WaitQueue> {
    let wait_queue = page.wait_queue();
    let old_flags = page
        .metadata()
        .flags
        .fetch_insert(PageFlags::LOCKED, Ordering::Acquire);
    (!old_flags.contains(PageFlags::LOCKED)).then_some(wait_queue)
}

fn lock_page(page: &CachePage) -> &'static WaitQueue {
    let wait_queue = page.wait_queue();
    wait_queue.wait_until(|| try_lock_page(page));
    wait_queue
}
