// SPDX-License-Identifier: MPL-2.0

//! Page-cache infrastructure shared by filesystems, memory mappings, and
//! writeback.
//!
//! This module is the filesystem-facing entry point to the page-cache
//! subsystem. A filesystem typically keeps one [`PageCache`] per file (or per
//! inode data stream) and uses it for buffered I/O, truncate/extend, and cache
//! invalidation.
//!
//! # Overview
//!
//! The subsystem is split into four layers with different responsibilities:
//!
//! - [`PageCache`] is the per-file façade used by filesystems. It exposes
//!   buffered I/O, resize, flush, and invalidation operations in filesystem
//!   terms.
//! - [`Vmo`] is the lower-level memory object underneath a page cache. It owns
//!   the page array, commits pages on demand, and is the abstraction shared
//!   with page-fault and mapping code.
//! - [`CachePage`] stores cached page contents, while
//!   [`cache_page::PageFlags`] records whether those contents are uninitialized,
//!   clean, dirty, or managed dirty.
//! - [`PageCacheBackend`] is the storage-facing contract used
//!   to make a page readable or durable. [`BlockAsPageCacheBackend`] is a
//!   helper interface for backends that can satisfy that contract with
//!   block-device BIOs.
//!
//! For a file with a backend, the steady-state flow is
//! `filesystem metadata -> PageCache -> Vmo -> PageCacheBackend -> block
//! device or remote server`. Anonymous page caches use the same `PageCache` / `Vmo` layers
//! without a backend.
//!
//! # Responsibility Boundary
//!
//! `PageCache` manages page-aligned cache capacity and cached contents. The
//! filesystem still owns file size, extent or block mapping metadata, and the
//! higher-level locking that keeps those decisions stable while the page cache
//! is accessed.
//!
//! Stay at [`PageCache`] when the caller is operating in filesystem terms. Drop
//! to [`VmoHandle`] only when code needs the lower-level memory-object interface
//! directly, such as `mmap` setup or page-fault handling.
//!
//! # Accessing a single page
//!
//! Use [`PageCache::lock_page`] to inspect or edit an existing page and
//! [`PageCache::lock_new_page`] to initialize a new page with zeros.
//! Both return the current page with its lock held. With a live backend,
//! reclaim and explicit eviction need that lock to detach the page.
//!
//! From lookup through unlock, the filesystem must keep the cache and backend
//! alive and the mapping from page index to backing storage stable.
//! Exclude truncation and [`PageCache::decommit_page`], since both can remove
//! the page from the cache before waiting for its lock.
//! For an anonymous cache, also exclude [`PageCache::evict_range`],
//! which discards pages without locking them.
//!
//! A retained [`CachePage`] keeps the frame alive even if another page takes
//! its place in the cache. Look up the index again before editing it.
//! If an operation requires the original frame, lock that frame and check
//! [`LockedCachePage::is_attached`] under the same filesystem locks.
//!
//! # Synchronization Model
//!
//! The page-cache subsystem serializes per-page state transitions, including
//! the state and writeback bits in [`cache_page::PageFlags`].
//!
//! [`PageCache`] is stored inside a filesystem-level lock or inode lock. It
//! prevents conflicting buffered I/O and resizing. However, it cannot prevent
//! concurrent page faults. They need to be synchronized with page table locks,
//! the reverse-mapping lock, and per-page locks. This module handles the
//! complexity in cooperation with [`super::vmar`].
//!
//! A complete overview of how cached file I/O ("read"/"write" below),
//! `O_DIRECT` file I/O ("read (direct)"/"write (direct)"), page cache
//! management operations ("resize"/"flush"/"evict"/"reclaim"), and page faults
//! ("fault (load)"/"fault (store)") interact with each other when they are
//! invoked concurrently is shown below.
//!
//! |                | read            | write           | read (direct) | write (direct)  | resize      | flush       | evict       | fault (load) | fault (store) | reclaim     |
//! |----------------|-----------------|-----------------|---------------|-----------------|-------------|-------------|-------------|--------------|---------------|-------------|
//! | read           | N/A             |                 |               |                 |             |             |             |              |               |             |
//! | write          | inode*          | inode*          |               |                 |             |             |             |              |               |             |
//! | read (direct)  | N/A             | (flush)         | N/A           |                 |             |             |             |              |               |             |
//! | write (direct) | (flush + evict) | (flush + evict) | inode*        | inode*          |             |             |             |              |               |             |
//! | resize         | inode           | inode           | inode         | inode           | inode       |             |             |              |               |             |
//! | flush          | N/A             | page            | (flush)       | (flush + evict) | rmap + page | rmap + page |             |              |               |             |
//! | evict          | N/A             | page            | (flush)       | (flush + evict) | rmap + page | rmap + page | rmap + page |              |               |             |
//! | fault (load)   | N/A             | N/A             | N/A           | (flush + evict) | PT + xarray | N/A         | PT + page   | N/A          |               |             |
//! | fault (store)  | N/A             | N/A             | (flush)       | (flush + evict) | PT + xarray | PT + page   | PT + page   | N/A          | N/A           |             |
//! | reclaim        | N/A             | page            | N/A           | N/A             | rmap + page | rmap + page | rmap + page | TODO         | TODO          | rmap + page |
//!
//! The annotations in the table are explained below.
//!
//!  - If two operations have no semantic conflicts, even if they are called
//!    concurrently (e.g., if both operations try to read something), the
//!    corresponding entry is noted as `N/A`.
//!
//!  - Userspace programs should not mix cached and direct file I/O. Otherwise,
//!    data corruption caused by the program will be the user's fault. The
//!    corresponding entry is noted as `(OP)` where `OP` is the operation
//!    inserted by the filesystem before starting direct file I/O, which
//!    ensures the correctness when the two operations are called
//!    **sequentially**.
//!
//!  - For two operations protected by the inode lock, the entry is noted as
//!    `inode` or `inode*`. The latter, `inode*`, means that lock usage is not
//!    yet enforced at the page cache layer or the Rust type level (i.e.,
//!    [`PageCache`] operations do not yet take `&mut self`).
//!
//!  - For file data, explicit `flush` and `evict` require at least the inode
//!    read lock.
//!
//!  - For metadata, `flush` can run without an inode lock if the filesystem
//!    keeps the cache alive, excludes user mappings, and keeps the page-to-block
//!    mapping stable throughout writeback.
//!
//!  - Background reclaim skips offsets covered by a registered shared or
//!    private mapping, even before a fault installs a page-table entry.
//!    It holds the reverse-mapping lock through removal to exclude new mappings.
//!
//!  - For interactions between page faults and page cache management, the
//!    correct order of multiple locks is important to ensure that the cached
//!    page is always in a consistent state, even when operations are called
//!    concurrently. The corresponding entry is noted as `LockA + LockB`. We
//!    use `rmap` to denote the reverse-mapping lock, `PT` to denote the page
//!    table lock, `page` to denote the page lock, and `xarray` to denote the
//!    lock of VMO pages. For details, see the comments in the implementation.

use core::{
    ops::{Deref, Range},
    sync::atomic::Ordering,
};

use align_ext::AlignExt;
use aster_block::{
    BlockDevice,
    bio::{BioCompleteFn, BioDirection, BioSegment, BioStatus},
    id::Bid,
};
use io_util::batch::IoBatch;
use ostd::mm::{Segment, VmIo, VmIoFill};
use smallvec::SmallVec;

use crate::prelude::*;

mod cache_page;
mod error_record;
mod readahead;
mod reclaim;
#[cfg(ktest)]
mod tests;
mod vmo;

pub use cache_page::CachePageMeta;
pub(crate) use cache_page::{CachePage, CachePageExt, LockedCachePage, OwnerFlags};
pub(crate) use error_record::ErrorObserver;
pub use error_record::ErrorRecord;
pub use readahead::Readahead;
pub(super) use reclaim::init_in_first_kthread;
pub(crate) use vmo::VmoFlags;
pub use vmo::{Vmo, VmoCommitError, VmoHandle, VmoMapMode, VmoOptions};

/// The page cache for a file-like object.
///
/// This is the abstraction a filesystem usually stores in an inode: it handles
/// buffered reads and writes, writeback, invalidation, and page-cache resizing,
/// while delegating per-page population and writeback to the underlying [`Vmo`].
///
/// A `PageCache` owns cached page contents and a page-aligned capacity. It does
/// not own:
///
/// - the filesystem's file size (EOF);
/// - extent or block-mapping metadata; or
/// - the higher-level synchronization that keeps metadata, buffered I/O,
///   invalidation, and VM mappings coherent.
///
/// Filesystems backed by persistent or remote storage create it with
/// [`PageCache::new_with_backend`] and a [`PageCacheBackend`]. Purely
/// in-memory filesystems can use [`PageCache::new_anon`] to get the same
/// buffered-I/O interface without a backend.
///
/// A `PageCache` is more than just a [`VmoHandle`] wrapper. It acts as a unique
/// handle to the underlying [`Vmo`], enabling additional operations and
/// enforcing the correct concurrency contract (see the module-level
/// documentation of [`crate::vm::page_cache`]). Typically, a user (such as a
/// file system) should place a `PageCache` inside a [`Mutex`] or [`RwMutex`].
/// Operations requiring exclusive access to the page cache handle require
/// `&mut self`, so a proper inode or file system lock must be obtained in
/// advance.
///
/// Reach for [`PageCache::as_vmo`] only when a lower-level consumer such as
/// memory mapping or page-fault code must operate on the underlying [`Vmo`]
/// directly.
#[derive(Debug)]
pub(crate) struct PageCache(VmoHandle);

impl PageCache {
    /// Creates a page cache with a backend and the specified initial capacity
    /// in bytes.
    pub(crate) fn new_with_backend(
        size: usize,
        backend: Weak<dyn PageCacheBackend>,
    ) -> Result<Self> {
        Ok(Self(VmoOptions::new_page_cache(size, backend).alloc()?))
    }

    /// Creates an anonymous page cache with the specified initial capacity in
    /// bytes.
    pub(crate) fn new_anon(size: usize) -> Result<Self> {
        Ok(Self(VmoOptions::new_anon(size).alloc()?))
    }

    /// Locks the current, initialized page at page index `index`.
    ///
    /// This may sleep while reading from the backend or waiting for the page
    /// lock.
    ///
    /// Until unlock, keep the cache and backend alive and prevent truncation,
    /// decommit, and reuse of this index.
    /// The page lock alone does not exclude writes through existing user mappings.
    /// See [Accessing a single page](crate::vm::page_cache#accessing-a-single-page).
    pub(crate) fn lock_page(&self, index: usize) -> Result<LockedCachePage> {
        self.0.lock_page(index)
    }

    /// Locks a new, zero-filled page at `index` without reading from the backend.
    ///
    /// In addition to the requirements of [`Self::lock_page`], exclude other
    /// users of this index and [decommit](Self::decommit_page) any old page first.
    ///
    /// Returns `EEXIST` if the page is already initialized and `EINVAL` if
    /// the cache has no backend or the index is out of bounds.
    pub(crate) fn lock_new_page(&self, index: usize) -> Result<LockedCachePage> {
        let vmo = self.0.as_backed_vmo().ok_or_else(|| errno!(EINVAL))?;
        let page = vmo.lock_uninit_page(index)?.ok_or_else(|| errno!(EEXIST))?;
        page.init_zeroed();
        Ok(page)
    }

    /// Submits a read on a cache miss.
    ///
    /// Wait for the batch and use [`Self::lock_page`] to access the data.
    /// Completion does not prevent eviction.
    pub(crate) fn read_page_async(&self, index: usize, batch: &mut IoBatch) -> Result<()> {
        let vmo = self.0.as_backed_vmo().ok_or_else(|| errno!(EINVAL))?;
        vmo.read_page_async(index, batch)
    }

    /// Decommits the page at `index` without starting writeback.
    ///
    /// This removes the page even if it is dirty or managed dirty, then waits
    /// for its lock and any outstanding writeback.
    /// The caller must exclude other users of this index until the call returns.
    ///
    /// Returns `EINVAL` if the cache has no live backend or the index is out of bounds.
    pub(crate) fn decommit_page(&self, index: usize) -> Result<()> {
        let vmo = self.0.as_backed_vmo().ok_or_else(|| errno!(EINVAL))?;
        if index >= self.size() / PAGE_SIZE {
            return Err(errno!(EINVAL));
        }

        let start = index * PAGE_SIZE;
        let rmap = self.0.rmap.lock();
        let pages = self.0.pages.lock();
        vmo.decommit_pages(rmap, pages, &(start..start + PAGE_SIZE))
    }

    /// Returns the wrapped [`VmoHandle`].
    pub(crate) fn as_vmo(&self) -> &VmoHandle {
        &self.0
    }

    /// Returns the current page-cache capacity in bytes.
    ///
    /// This size is page-aligned and may exceed the file size. The filesystem
    /// remains responsible for tracking EOF separately.
    pub(crate) fn size(&self) -> usize {
        self.0.size()
    }

    /// Resizes the page-cache capacity to cover a new file size.
    ///
    /// The cache capacity is `new_file_size` rounded up to a page boundary.
    /// Growing the file zeroes newly exposed bytes in the old partial page.
    /// Shrinking it zeroes discarded bytes in the last retained page
    /// and decommits pages beyond it.
    ///
    /// Filesystems that can identify pages backed by zeros can use
    /// [`Self::resize_with_tail`] to avoid unnecessary allocation and writeback.
    ///
    /// New pages are allocated lazily on extension. Extending the page cache
    /// can still fail when reading the old tail page or zeroing newly exposed
    /// bytes. Shrinking may fail because it can zero-fill or decommit existing
    /// pages.
    ///
    /// # Size Synchronization
    ///
    /// `PageCache::resize` only updates the page-aligned [`Vmo`] capacity. The
    /// filesystem must keep that capacity synchronized with its own file size
    /// under the same inode- or file-level lock that excludes conflicting
    /// buffered I/O and resizing.
    ///
    /// The required ordering is:
    ///
    /// - When extending a file, update the file size before increasing
    ///   [`Vmo::size`] so subsequent reads can observe the new range.
    /// - When truncating a file, shrink [`Vmo::size`] before decreasing the
    ///   file size so reads beyond the new EOF cannot observe stale cached
    ///   pages.
    ///
    /// Accordingly, `old_file_size` must be the pre-resize file size captured
    /// inside that resize critical section.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ostd::mm::PAGE_SIZE;
    ///
    /// use crate::vm::page_cache::PageCache;
    ///
    /// let mut page_cache = PageCache::new_anon(0).unwrap();
    ///
    /// // Extend: publish the new file size first, then grow the page cache
    /// // with the previous file size.
    /// let mut file_size = PAGE_SIZE + 123;
    /// page_cache.resize(file_size, 0).unwrap();
    /// assert_eq!(page_cache.size(), 2 * PAGE_SIZE);
    ///
    /// // Truncate: shrink the page cache first, while passing the old file
    /// // size captured in the same critical section.
    /// let old_file_size = file_size;
    /// file_size = 512;
    /// page_cache.resize(file_size, old_file_size).unwrap();
    /// assert_eq!(page_cache.size(), PAGE_SIZE);
    /// ```
    pub(crate) fn resize(&mut self, new_file_size: usize, old_file_size: usize) -> Result<()> {
        self.resize_with_tail(new_file_size, old_file_size, |_| {
            Ok(TailBacking::MayContainData)
        })
    }

    /// Resizes the cache like [`Self::resize`], consulting the filesystem about
    /// the partial page that needs zeroing.
    ///
    /// If a partial page needs zeroing, calls `tail_backing_fn` once with its
    /// page index before taking cache locks or changing the capacity.
    /// An error from the callback leaves the cache unchanged.
    /// Keep the mapping stable through the resize, including against
    /// writeback that could allocate a block.
    ///
    /// Return [`TailBacking::ReadsAsZero`] only when a fresh backend read would
    /// supply zeros for the whole page. In this case, only a resident page
    /// is updated and its dirty state is preserved.
    pub(crate) fn resize_with_tail(
        &mut self,
        new_file_size: usize,
        old_file_size: usize,
        tail_backing_fn: impl FnOnce(usize) -> Result<TailBacking>,
    ) -> Result<()> {
        let vmo = &self.0;
        assert!(vmo.flags.contains(VmoFlags::RESIZABLE));

        let start = new_file_size.min(old_file_size);
        let end = new_file_size
            .max(old_file_size)
            .min(start.align_up(PAGE_SIZE));
        if start < end {
            match tail_backing_fn(start / PAGE_SIZE)? {
                TailBacking::MayContainData => self.fill_zeros(start..end)?,
                TailBacking::ReadsAsZero => self.zero_cached_tail(start..end)?,
            }
        }

        let rmap = if new_file_size < old_file_size {
            Some(vmo.rmap.lock())
        } else {
            None
        };

        let new_cache_size = new_file_size.align_up(PAGE_SIZE);
        let locked_pages = vmo.pages.lock();
        let old_cache_size = vmo.size();
        if new_cache_size == old_cache_size {
            return Ok(());
        }

        vmo.size.store(new_cache_size, Ordering::Release);

        if let Some(locked_rmap) = rmap {
            let decommit_range = new_cache_size..old_cache_size;
            if let Some(backed_vmo) = vmo.as_backed_vmo() {
                backed_vmo.decommit_pages(locked_rmap, locked_pages, &decommit_range)?;
            } else {
                vmo.decommit_unbacked_pages(locked_rmap, locked_pages, decommit_range)?;
            }
        }

        Ok(())
    }

    /// Zeros part of a page whose backend already supplies zeros.
    fn zero_cached_tail(&self, range: Range<usize>) -> Result<()> {
        let Some(page) = self.0.lock_cached_page(range.start / PAGE_SIZE) else {
            return Ok(());
        };
        let state = page.state();
        if state.is_managed_dirty() {
            return Err(errno!(EBUSY, "managed pages require explicit write access"));
        }

        // A shared mapping may have dirtied the page before block allocation.
        // Preserve those writes outside the range and leave the dirty bit intact.
        if !state.is_uninit() {
            page.fill_zeros(range.start % PAGE_SIZE, range.len())?;
        }
        Ok(())
    }

    /// Flushes dirty pages in the specified range to the backend storage.
    ///
    /// This walks the current cache contents, submits writeback for pages that
    /// are dirty when this pass reaches them, and waits for the submitted I/O
    /// to complete.
    ///
    /// Filesystems that need `fsync`-like guarantees must still exclude
    /// concurrent writers or repeat the operation until their own ordering
    /// requirements are met.
    ///
    /// If the given range exceeds the current size of the page cache, only the pages within
    /// the valid range will be flushed.
    ///
    /// Reports errors from this flush. Callers must check historical errors
    /// separately after synchronization, even if the cache is empty.
    pub(crate) fn flush_range(&self, range: Range<usize>) -> Result<()> {
        let Some(vmo) = self.0.as_backed_vmo() else {
            return Ok(());
        };

        vmo.flush_dirty_pages(&range)
    }

    /// Evicts clean pages overlapping the specified range from the page cache.
    ///
    /// With a live backend, removal is limited to initialized clean pages.
    /// For an anonymous cache or a cache whose backend has expired, all
    /// overlapping pages are discarded.
    ///
    /// Callers must hold the filesystem-level lock that serializes operations
    /// in the target range. Partial boundary pages are evicted in full; callers
    /// such as hole punching must preserve bytes outside the range separately.
    pub(crate) fn evict_range(&self, range: Range<usize>) -> Result<()> {
        if let Some(vmo) = self.0.as_backed_vmo() {
            return vmo.evict_up_to_date_pages(&range);
        }

        let range = range.start..range.end.min(self.size());
        if range.is_empty() {
            return Ok(());
        }

        let locked_rmap = self.0.rmap().lock();
        let locked_pages = self.0.pages.lock();
        self.0
            .decommit_unbacked_pages(locked_rmap, locked_pages, range)
    }

    /// Flushes dirty pages and then evicts clean pages in the specified range.
    ///
    /// This is the standard preparation step before issuing direct I/O that must
    /// bypass the page cache. It uses the same locking requirements as
    /// [`PageCache::flush_range`] and [`PageCache::evict_range`].
    pub(crate) fn invalidate_range(&self, range: Range<usize>) -> Result<()> {
        let Some(vmo) = self.0.as_backed_vmo() else {
            return Ok(());
        };

        vmo.flush_dirty_pages(&range)?;
        vmo.evict_up_to_date_pages(&range)
    }

    /// Fills the specified range of the page cache with zeros.
    ///
    /// Callers must hold the filesystem-level lock that serializes operations in
    /// the target range.
    pub(crate) fn fill_zeros(&self, range: Range<usize>) -> Result<()> {
        self.0.fill_zeros(range)
    }

    /// Reads exactly `len` bytes using the open file's readahead when available.
    ///
    /// Has the same writer and zero-length semantics as [`crate::util::ReadWithLen::read_with_len`].
    pub(crate) fn read_buffered_with_len(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        len: usize,
        readahead: Option<&Readahead>,
    ) -> ostd::Result<()> {
        debug_assert!(len <= writer.avail());
        if len == 0 {
            return Ok(());
        }

        {
            let mut limited_writer = writer.clone_exclusive();
            limited_writer.limit(len);
            self.read_buffered(offset, &mut limited_writer, readahead)?;
        }
        writer.skip(len);
        Ok(())
    }

    /// Reads through the page cache, using an open file's readahead when available.
    pub(crate) fn read_buffered(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        readahead: Option<&Readahead>,
    ) -> ostd::Result<()> {
        self.0.read(offset, writer, readahead)?;
        Ok(())
    }

    /// Submits missing pages in a byte range without waiting for their completion.
    ///
    /// The backend may still block while preparing or submitting reads. Callers
    /// must exclude invalidation when they need the prefetched pages retained.
    pub(crate) fn prefetch(&self, range: Range<usize>) -> Result<()> {
        if range.start >= range.end {
            return Ok(());
        }
        if range.end > self.size() {
            return Err(errno!(EINVAL, "prefetch range exceeds page cache size"));
        }
        self.0.readahead(vmo::get_page_idx_range(&range), None)
    }
}

impl VmIo for PageCache {
    fn read(&self, offset: usize, writer: &mut VmWriter) -> ostd::Result<()> {
        self.read_buffered(offset, writer, None)
    }

    // TODO: This should require `&mut` to ensure that the caller holds the
    // inode lock. However, we need to fix the exfat code first, since it does
    // not hold the write lock when handling `write()`.
    fn write(&self, offset: usize, reader: &mut VmReader) -> ostd::Result<()> {
        self.0.write(offset, reader)?;
        Ok(())
    }
}

/// The contents a backend would supply for the tail page during [`PageCache::resize_with_tail`].
///
/// The cached page may contain newer data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TailBacking {
    /// The backend may contain data. Zero the range through the normal write path.
    MayContainData,
    /// The backend supplies zeros for the entire page. Only cached bytes need updating.
    ReadsAsZero,
}

/// A storage backend for a backed [`PageCache`].
///
/// This trait is the high-level contract used by the page-cache layer to load
/// page contents from storage and write dirty contents back. A successful read
/// makes the requested page usable by readers; a successful write makes the
/// page's current contents durable in the backend.
///
/// Direct implementations are useful for storage that does not naturally expose
/// block-device BIOs, such as network filesystems. Filesystems backed by block
/// devices usually implement [`BlockAsPageCacheBackend`] instead.
pub(crate) trait PageCacheBackend: Sync + Send {
    /// Returns this data stream's writeback error record, if independently tracked.
    ///
    /// File data backends return `Some` for per-open error reporting through
    /// `fsync` and `fdatasync`. All VMOs for the same stream share this record,
    /// which must be distinct from [`Self::fs_error_record`].
    ///
    /// The default `None` suits shared metadata caches, such as inode tables,
    /// whose failures are recorded only in [`Self::fs_error_record`].
    ///
    /// Its presence and identity must remain stable for the backend's lifetime.
    fn local_error_record(&self) -> Option<&Arc<ErrorRecord>> {
        None
    }

    /// Returns the owning filesystem's aggregate writeback error record.
    ///
    /// All data and metadata backends of one filesystem share this record
    /// for `syncfs` error reporting, even before that reporting is implemented.
    /// Its identity must remain stable throughout the backend's lifetime.
    ///
    /// Failed writeback completions must update this and any local record
    /// before clearing writeback state and waking waiters.
    /// Submission errors are returned directly; successful writes do not clear history.
    fn fs_error_record(&self) -> &Arc<ErrorRecord>;

    /// Reads a page from the backend asynchronously.
    ///
    /// The caller may try to pass an index that exceeds the size of the
    /// underlying backend (e.g., the file size). This can occur if file
    /// truncation and a page fault occur at the same time. If this happens,
    /// this method should fail with `EINVAL`.
    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()>;

    /// Reads multiple pages from the backend asynchronously.
    ///
    /// Backends that can process several pages in one request should override
    /// this method. The default implementation submits each page separately.
    fn read_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        for (idx, locked_page) in pages.into_indexed() {
            self.read_page_async(idx, locked_page, io_batch)?;
        }
        Ok(())
    }

    /// Writes a page to the backend asynchronously.
    ///
    /// If the caller tries to pass an index that exceeds the size of the
    /// underlying backend (e.g., the file size), this method should fail with
    /// `EINVAL`. Note that this cannot happen until we support concurrent file
    /// truncation and page writeback.
    //
    // TODO: Revise this behavior once file truncation and page writeback can
    // happen concurrently.
    fn write_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()>;

    /// Writes multiple pages to the backend asynchronously.
    ///
    /// Backends that can process several pages in one request should override
    /// this method. The default implementation submits each page separately.
    fn write_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        for (idx, locked_page) in pages.into_indexed() {
            self.write_page_async(idx, locked_page, io_batch)?;
        }
        Ok(())
    }
}

impl dyn PageCacheBackend {
    /// Reads a page from the backend synchronously.
    pub(crate) fn read_page(&self, idx: usize, page: LockedCachePage) -> Result<()> {
        let mut io_batch = IoBatch::with_capacity(1);
        self.read_page_async(idx, page, &mut io_batch)?;
        io_batch.wait_all()?;
        Ok(())
    }
}

/// A non-empty run of consecutive logical page-cache indices.
///
/// The first item is at [`Self::start_idx`], and every following item is at the
/// next index.
pub(crate) struct PageRun<'a> {
    start_idx: usize,
    pages: &'a mut dyn ExactSizeIterator<Item = LockedCachePage>,
}

impl Iterator for PageRun<'_> {
    type Item = LockedCachePage;

    fn next(&mut self) -> Option<Self::Item> {
        let page = self.pages.next()?;
        self.start_idx += 1;
        Some(page)
    }
}

impl<'a> PageRun<'a> {
    pub(super) fn new<I>(start_idx: usize, pages: &'a mut I) -> Self
    where
        I: ExactSizeIterator<Item = LockedCachePage>,
    {
        debug_assert!(pages.len() > 0);
        Self { start_idx, pages }
    }

    /// Returns the first logical page index in the run.
    pub(crate) fn start_idx(&self) -> usize {
        self.start_idx
    }

    /// Returns the number of pages in the run.
    pub(crate) fn len(&self) -> usize {
        self.pages.len()
    }

    /// Returns the ordered pages paired with their logical indices.
    fn into_indexed(self) -> impl ExactSizeIterator<Item = (usize, LockedCachePage)> {
        let start_idx = self.start_idx;
        self.pages
            .enumerate()
            .map(move |(offset, page)| (start_idx + offset, page))
    }

    /// Prepares and submits consecutive pages as device-limited read BIOs.
    ///
    /// Page `i` is submitted to device block `start_bid + i`, so the block
    /// range must be physically contiguous. Otherwise pages may be filled
    /// from wrong blocks.
    ///
    /// `len` must not exceed the number of pages remaining in this run.
    pub(crate) fn submit_contiguous_read_pages(
        &mut self,
        block_device: &dyn BlockDevice,
        start_bid: Bid,
        len: usize,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if self.len() < len {
            return Err(errno!(EINVAL, "page run is shorter than len"));
        }

        let max_segments = block_device.metadata().max_nr_segments_per_bio.max(1);
        let mut start_bid = start_bid;
        let mut remaining_pages = len;

        while remaining_pages > 0 {
            let nr_pages = max_segments.min(remaining_pages);
            let mut bio_segments = Vec::with_capacity(nr_pages);
            let mut complete_fns = Vec::with_capacity(nr_pages);
            for locked_page in self.by_ref().take(nr_pages) {
                let (bio_segment, complete_fn) = prepare_read_page(locked_page);
                bio_segments.push(bio_segment);
                complete_fns.push(complete_fn);
            }

            let complete_fn = Box::new(move |status| {
                for complete_fn in complete_fns {
                    complete_fn(status);
                }
            });
            block_device.read_blocks_async(start_bid, bio_segments, Some(complete_fn), io_batch)?;
            start_bid = start_bid + nr_pages as u64;
            remaining_pages -= nr_pages;
        }

        Ok(())
    }

    /// Prepares and submits consecutive pages as device-limited write BIOs.
    ///
    /// Page `i` is submitted to device block `start_bid + i`, so the block
    /// range must be physically contiguous. Otherwise writes may corrupt
    /// unrelated blocks.
    ///
    /// `len` must not exceed the number of pages remaining in this run.
    pub(crate) fn submit_contiguous_write_pages(
        &mut self,
        block_device: &dyn BlockDevice,
        start_bid: Bid,
        len: usize,
        backend: &dyn BlockAsPageCacheBackend,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if self.len() < len {
            return Err(errno!(EINVAL, "page run is shorter than len"));
        }

        let local_error_record = backend.local_error_record();
        let fs_error_record = backend.fs_error_record();
        let max_segments = block_device.metadata().max_nr_segments_per_bio.max(1);
        let mut start_bid = start_bid;
        let mut remaining_pages = len;

        while remaining_pages > 0 {
            let nr_pages = max_segments.min(remaining_pages);
            let mut bio_segments = Vec::with_capacity(nr_pages);
            let mut pages = Vec::with_capacity(nr_pages);
            for locked_page in self.by_ref().take(nr_pages) {
                let (bio_segment, locked_page) = prepare_write_page_segment(locked_page);
                bio_segments.push(bio_segment);
                pages.push(locked_page);
            }

            let local_error_record = local_error_record.cloned();
            let fs_error_record = fs_error_record.clone();
            let completion_pages: SmallVec<[CachePage; 1]> =
                pages.iter().map(|page| page.deref().clone()).collect();
            let complete_fn = Box::new(move |status| {
                record_writeback_result(local_error_record.as_deref(), &fs_error_record, status);
                for page in completion_pages.iter() {
                    page.clear_writing_back();
                }
            });
            block_device.write_blocks_async(
                start_bid,
                bio_segments,
                Some(complete_fn),
                io_batch,
            )?;
            for page in pages {
                page.finish_writeback_submission();
            }
            start_bid = start_bid + nr_pages as u64;
            remaining_pages -= nr_pages;
        }

        Ok(())
    }
}

/// A block-I/O object that can serve as a [`PageCacheBackend`].
///
/// This trait is a convenience layer for filesystems whose cached file data is
/// served by block I/O. Implementors submit the supplied [`BioSegment`] for the
/// page at the requested index.
///
/// The blanket [`PageCacheBackend`] implementation adapts this trait to the
/// generic page-cache backend contract.
///
/// The `complete_fn` passed to submit methods may run from interrupt context,
/// so implementations must not allocate, take blocking locks, or hold a lock
/// that a waiter on the page wait queue may already hold.
pub(crate) trait BlockAsPageCacheBackend: Sync + Send {
    /// Returns this data stream's writeback error record, defaulting to `None`.
    ///
    /// Follows the contract of [`PageCacheBackend::local_error_record`].
    fn local_error_record(&self) -> Option<&Arc<ErrorRecord>> {
        None
    }

    /// Returns the owning filesystem's aggregate writeback error record.
    ///
    /// Follows the contract of [`PageCacheBackend::fs_error_record`].
    /// Default write methods record failures before waking waiters;
    /// overrides must preserve this ordering.
    fn fs_error_record(&self) -> &Arc<ErrorRecord>;

    /// Submits read I/O for the page at `idx`.
    ///
    /// `bio_segment` identifies the page memory that must receive the data.
    /// Implementations must attach `complete_fn` to the underlying
    /// asynchronous I/O so the page-cache layer can mark successful
    /// reads up to date and release the page lock.
    ///
    /// If the page only contains zeros, implementations may call `complete_fn`
    /// with [`BioStatus::Zeros`], skip I/O, and leave `bio_segment` unfilled.
    ///
    /// Implementations should fail with `EINVAL` for an out-of-bounds `idx`.
    /// See also [`PageCacheBackend::read_page_async`].
    fn submit_read_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()>;

    /// Submits read I/O for a logical run of locked cache pages.
    ///
    /// Backends that can process several pages in one request should override
    /// this method. The default implementation submits each page separately.
    ///
    /// Implementations should fail with `EINVAL` for an out-of-bounds `idx`.
    /// See also [`PageCacheBackend::read_page_async`].
    fn submit_read_page_run(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        for (idx, locked_page) in pages.into_indexed() {
            let (bio_segment, complete_fn) = prepare_read_page(locked_page);
            self.submit_read_bio(idx, bio_segment, complete_fn, io_batch)?;
        }
        Ok(())
    }

    /// Submits write I/O for the page at `idx`.
    ///
    /// `bio_segment` contains the stable page snapshot that must be written.
    /// Implementations must attach `complete_fn` to the underlying
    /// asynchronous I/O so the page-cache layer can finish writeback
    /// bookkeeping and report failures.
    ///
    /// Implementations should fail with `EINVAL` for an out-of-bounds `idx`.
    /// See also [`PageCacheBackend::write_page_async`].
    fn submit_write_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()>;

    /// Submits write I/O for a logical run of locked cache pages.
    ///
    /// Backends that can process several pages in one request should override
    /// this method. The default implementation submits each page separately.
    ///
    /// Implementations should fail with `EINVAL` for an out-of-bounds `idx`.
    /// See also [`PageCacheBackend::write_page_async`].
    fn submit_write_page_run(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        for (idx, locked_page) in pages.into_indexed() {
            let (bio_segment, locked_page, complete_fn) = prepare_write_page(
                locked_page,
                self.local_error_record(),
                self.fs_error_record(),
            );
            self.submit_write_bio(idx, bio_segment, complete_fn, io_batch)?;
            locked_page.finish_writeback_submission();
        }
        Ok(())
    }
}

impl<T: BlockAsPageCacheBackend> PageCacheBackend for T {
    fn local_error_record(&self) -> Option<&Arc<ErrorRecord>> {
        BlockAsPageCacheBackend::local_error_record(self)
    }

    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        BlockAsPageCacheBackend::fs_error_record(self)
    }

    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let (bio_segment, complete_fn) = prepare_read_page(locked_page);
        self.submit_read_bio(idx, bio_segment, complete_fn, io_batch)
    }

    fn read_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        self.submit_read_page_run(pages, io_batch)
    }

    fn write_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let (bio_segment, locked_page, complete_fn) = prepare_write_page(
            locked_page,
            PageCacheBackend::local_error_record(self),
            PageCacheBackend::fs_error_record(self),
        );
        self.submit_write_bio(idx, bio_segment, complete_fn, io_batch)?;
        locked_page.finish_writeback_submission();
        Ok(())
    }

    fn write_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        self.submit_write_page_run(pages, io_batch)
    }
}

fn prepare_read_page(locked_page: LockedCachePage) -> (BioSegment, BioCompleteFn) {
    let bio_segment = BioSegment::new_from_segment(
        Segment::from(locked_page.deref().clone()).into(),
        BioDirection::FromDevice,
    );

    let complete_fn = Box::new(move |status| {
        if status == BioStatus::Zeros {
            locked_page.init_zeroed();
        } else if status == BioStatus::Complete {
            locked_page.set_initialized();
        }
        // Dropping `locked_page` releases the page lock.
    });
    (bio_segment, complete_fn)
}

fn prepare_write_page(
    locked_page: LockedCachePage,
    local_error_record: Option<&Arc<ErrorRecord>>,
    fs_error_record: &Arc<ErrorRecord>,
) -> (BioSegment, LockedCachePage, BioCompleteFn) {
    let (bio_segment, locked_page) = prepare_write_page_segment(locked_page);
    let page = locked_page.deref().clone();
    let local_error_record = local_error_record.cloned();
    let fs_error_record = fs_error_record.clone();
    let complete_fn = Box::new(move |status| {
        record_writeback_result(local_error_record.as_deref(), &fs_error_record, status);
        page.clear_writing_back();
    });
    (bio_segment, locked_page, complete_fn)
}

fn prepare_write_page_segment(mut locked_page: LockedCachePage) -> (BioSegment, LockedCachePage) {
    locked_page.start_writeback();

    let bio_segment = BioSegment::new_from_segment(
        Segment::from(locked_page.deref().clone()).into(),
        BioDirection::ToDevice,
    );

    (bio_segment, locked_page)
}

fn record_writeback_result(
    local_error_record: Option<&ErrorRecord>,
    fs_error_record: &ErrorRecord,
    status: BioStatus,
) {
    if status != BioStatus::Complete {
        let errno = Error::from(status).error();
        // Record failures before waking waiters, including concurrent flushes.
        // Reference: <https://elixir.bootlin.com/linux/v6.12/source/fs/buffer.c>.
        if let Some(local_error_record) = local_error_record {
            local_error_record.record(errno);
        }
        fs_error_record.record(errno);

        // Leave failed pages clean to avoid endless retries on persistent faults.
        ostd::error!("writeback I/O failed with status {status:?}; data may be lost");
    }
}
