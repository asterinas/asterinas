// SPDX-License-Identifier: MPL-2.0

//! Enabling linked lists of frames without heap allocation.
//!
//! This module leverages the customizability of the metadata system (see
//! [super::meta]) to allow any type of frame to be used in a linked list.

use core::{
    cell::Cell,
    fmt::{self, Debug},
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr::NonNull,
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    Frame, mapping,
    meta::{AnyFrameMeta, get_slot},
    unique::UniqueFrame,
    untyped::AnyUFrameMeta,
};
use crate::{
    arch::mm::PagingConsts,
    mm::{Paddr, Vaddr},
    panic::abort,
};

/// A linked list of frames.
///
/// Two key features that [`LinkedList`] is different from
/// [`alloc::collections::LinkedList`] is that:
///  1. It is intrusive, meaning that the links are part of the frame metadata.
///     This allows the linked list to be used without heap allocation. But it
///     disallows a frame to be in multiple linked lists at the same time.
///  2. By default, the linked list exclusively owns the frames, meaning that it
///     takes unique pointers [`UniqueFrame`]. Other callers cannot
///     [`from_in_use`] a frame that is inside such a linked list.
///     See [`SharedFrameList`] for a linked list of shared frames.
///  3. With unique frames, we also allow creating cursors at a specific frame,
///     allowing $O(1)$ removal without iterating through the list at a cost of some checks.
///
/// # Example
///
/// To create metadata types that allows linked list links, wrap the metadata
/// type in [`Link`]:
///
/// ```rust
/// use ostd::{
///     mm::{frame::{linked_list::{Link, LinkedList}, Frame}, FrameAllocOptions},
///     impl_untyped_frame_meta_for,
/// };
///
/// #[derive(Debug)]
/// struct MyMeta { mark: usize }
///
/// type MyFrame = Frame<Link<MyMeta>>;
///
/// impl_untyped_frame_meta_for!(MyMeta);
///
/// let alloc_options = FrameAllocOptions::new();
/// let frame1 = alloc_options.alloc_frame_with(Link::new(MyMeta { mark: 1 })).unwrap();
/// let frame2 = alloc_options.alloc_frame_with(Link::new(MyMeta { mark: 2 })).unwrap();
///
/// let mut list = LinkedList::new();
/// list.push_front(frame1.try_into().unwrap());
/// list.push_front(frame2.try_into().unwrap());
///
/// let mut cursor = list.cursor_front_mut();
/// assert_eq!(cursor.current_meta().unwrap().mark, 2);
/// cursor.move_next();
/// assert_eq!(cursor.current_meta().unwrap().mark, 1);
/// ```
///
/// [`from_in_use`]: super::Frame::from_in_use
#[expect(private_bounds)]
pub struct LinkedList<M, F = UniqueFrame<Link<M>>>
where
    Link<M>: AnyFrameMeta,
    F: FrameHandle<Link<M>>,
{
    front: Option<NonNull<Link<M>>>,
    back: Option<NonNull<Link<M>>>,
    /// The number of frames in the list.
    size: usize,
    /// A lazily initialized ID, used to check whether a frame is in the list.
    /// 0 means uninitialized.
    list_id: u64,
    item_marker: PhantomData<F>,
}

/// A linked list of shared frames.
///
/// The list owns one reference to each frame. Other callers can hold
/// references to the same frame while it is in the list.
pub type SharedFrameList<M> = LinkedList<M, Frame<Link<M>>>;

// SAFETY: Only the pointers are not `Send` when `F` is `Send`. We only
// access the links through a mutable reference to the list they belong to.
unsafe impl<M, F> Send for LinkedList<M, F>
where
    Link<M>: AnyFrameMeta,
    F: FrameHandle<Link<M>> + Send,
{
}

// SAFETY: Shared references to a list do not allow access to its links.
unsafe impl<M, F> Sync for LinkedList<M, F>
where
    Link<M>: AnyFrameMeta,
    F: FrameHandle<Link<M>> + Sync,
{
}

impl<M, F> Default for LinkedList<M, F>
where
    Link<M>: AnyFrameMeta,
    F: FrameHandle<Link<M>>,
{
    fn default() -> Self {
        Self::new()
    }
}

#[expect(private_bounds)]
impl<M, F> LinkedList<M, F>
where
    Link<M>: AnyFrameMeta,
    F: FrameHandle<Link<M>>,
{
    /// Creates a new linked list.
    pub const fn new() -> Self {
        Self {
            front: None,
            back: None,
            size: 0,
            list_id: 0,
            item_marker: PhantomData,
        }
    }

    /// Gets the number of frames in the linked list.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Tells if the linked list is empty.
    pub fn is_empty(&self) -> bool {
        let is_empty = self.size == 0;
        debug_assert_eq!(is_empty, self.front.is_none());
        debug_assert_eq!(is_empty, self.back.is_none());
        is_empty
    }

    /// Pops a frame from the front of the linked list.
    pub fn pop_front(&mut self) -> Option<F> {
        let node = self.front?;
        // SAFETY: The front node belongs to this list.
        Some(unsafe { self.take_node(node) })
    }

    /// Removes a node from the list and returns its frame handle.
    ///
    /// # Safety
    ///
    /// `node` must belong to this list, which owns its forgotten `F` handle.
    unsafe fn take_node(&mut self, node: NonNull<Link<M>>) -> F {
        // SAFETY: The node belongs to this list and we have exclusive access to its links.
        let link = unsafe { node.as_ref() };
        let prev = link.prev.get();
        let next = link.next.get();

        if let Some(prev) = prev {
            // SAFETY: The previous node belongs to the same list.
            let prev = unsafe { prev.as_ref() };
            debug_assert_eq!(prev.next.get(), Some(node));
            prev.next.set(next);
        } else {
            self.front = next;
        }

        if let Some(next) = next {
            // SAFETY: The next node belongs to the same list.
            let next = unsafe { next.as_ref() };
            debug_assert_eq!(next.prev.get(), Some(node));
            next.prev.set(prev);
        } else {
            self.back = prev;
        }

        link.next.set(None);
        link.prev.set(None);
        self.size -= 1;

        let paddr = mapping::meta_to_frame::<PagingConsts>(node.as_ptr() as Vaddr);
        // SAFETY: Insertion forgot exactly one handle. Its links are now clear
        // and we no longer access them after releasing membership.
        unsafe { F::restore(paddr) }
    }

    /// Inserts a detached node before `next`, or at the back if `next` is `None`.
    ///
    /// # Safety
    ///
    /// `node` must be a detached node whose membership this list has claimed.
    /// `next`, if present, must belong to this list. The caller must transfer an
    /// owned `F` handle to the list before returning.
    unsafe fn insert_node(&mut self, node: NonNull<Link<M>>, next: Option<NonNull<Link<M>>>) {
        // SAFETY: The caller has claimed the detached node for this list.
        let link = unsafe { node.as_ref() };
        debug_assert!(link.prev.get().is_none());
        debug_assert!(link.next.get().is_none());

        // SAFETY: The next node, if present, belongs to this list.
        let next_link = next.map(|next| unsafe { next.as_ref() });
        let prev = next_link.map_or(self.back, |link| link.prev.get());
        if let Some(prev) = prev {
            // SAFETY: The previous node belongs to the same list.
            let prev = unsafe { prev.as_ref() };
            debug_assert_eq!(prev.next.get(), next);
            prev.next.set(Some(node));
        } else {
            debug_assert_eq!(self.front, next);
            self.front = Some(node);
        }

        if let Some(next_link) = next_link {
            next_link.prev.set(Some(node));
        } else {
            self.back = Some(node);
        }
        link.prev.set(prev);
        link.next.set(next);
        self.size += 1;
    }

    fn lazy_get_id(&mut self) -> u64 {
        // FIXME: Self-incrementing IDs may overflow, while `core::pin::Pin`
        // is not compatible with locks. Think about a better solution.
        static LIST_ID_ALLOCATOR: AtomicU64 = AtomicU64::new(1);
        const MAX_LIST_ID: u64 = i64::MAX as u64;

        if self.list_id == 0 {
            let id = LIST_ID_ALLOCATOR.fetch_add(1, Ordering::Relaxed);
            if id >= MAX_LIST_ID {
                crate::error!("The frame list ID allocator has exhausted.");
                abort();
            }
            self.list_id = id;
            id
        } else {
            self.list_id
        }
    }
}

impl<M> LinkedList<M>
where
    Link<M>: AnyFrameMeta,
{
    /// Pushes a frame to the front of the linked list.
    pub fn push_front(&mut self, frame: UniqueFrame<Link<M>>) {
        self.cursor_front_mut().insert_before(frame);
    }

    /// Pushes a frame to the back of the linked list.
    pub fn push_back(&mut self, frame: UniqueFrame<Link<M>>) {
        self.cursor_at_ghost_mut().insert_before(frame);
    }

    /// Pops a frame from the back of the linked list.
    pub fn pop_back(&mut self) -> Option<UniqueFrame<Link<M>>> {
        self.cursor_back_mut().take_current()
    }

    /// Tells if a frame is in the list.
    pub fn contains(&mut self, frame: Paddr) -> bool {
        let Ok(slot) = get_slot(frame) else {
            return false;
        };
        slot.in_list.load(Ordering::Relaxed) == self.lazy_get_id()
    }

    /// Gets a cursor at the specified frame if the frame is in the list.
    ///
    /// This method fail if [`Self::contains`] returns `false`.
    pub fn cursor_mut_at(&mut self, frame: Paddr) -> Option<CursorMut<'_, M>> {
        let Ok(slot) = get_slot(frame) else {
            return None;
        };
        let contains = slot.in_list.load(Ordering::Relaxed) == self.lazy_get_id();
        if contains {
            Some(CursorMut {
                list: self,
                current: Some(NonNull::new(slot.as_meta_ptr::<Link<M>>()).unwrap()),
            })
        } else {
            None
        }
    }

    /// Gets a cursor at the front that can mutate the linked list links.
    ///
    /// If the list is empty, the cursor points to the "ghost" non-element.
    pub fn cursor_front_mut(&mut self) -> CursorMut<'_, M> {
        let current = self.front;
        CursorMut {
            list: self,
            current,
        }
    }

    /// Gets a cursor at the back that can mutate the linked list links.
    ///
    /// If the list is empty, the cursor points to the "ghost" non-element.
    pub fn cursor_back_mut(&mut self) -> CursorMut<'_, M> {
        let current = self.back;
        CursorMut {
            list: self,
            current,
        }
    }

    /// Gets a cursor at the "ghost" non-element that can mutate the linked list links.
    fn cursor_at_ghost_mut(&mut self) -> CursorMut<'_, M> {
        CursorMut {
            list: self,
            current: None,
        }
    }
}

impl<M> SharedFrameList<M>
where
    Link<M>: AnyFrameMeta,
{
    /// Pushes a frame to the back of the linked list.
    ///
    /// Returns the supplied frame if it is already in a linked list.
    pub fn push_back(&mut self, frame: Frame<Link<M>>) -> Result<(), Frame<Link<M>>> {
        let id = self.lazy_get_id();
        if frame
            .slot()
            .in_list
            .compare_exchange(0, id, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(frame);
        }
        let node = NonNull::from(frame.meta());
        // SAFETY: The acquire CAS claims exclusive link access and observes any
        // earlier removal. No list can claim this node until we release it.
        unsafe { self.insert_node(node, None) };
        let _ = frame.into_raw();
        Ok(())
    }

    /// Removes the specified frame if it is in the list.
    pub fn remove(&mut self, frame: &Frame<Link<M>>) -> Option<Frame<Link<M>>> {
        if self.list_id == 0 || frame.slot().in_list.load(Ordering::Relaxed) != self.list_id {
            return None;
        }
        // SAFETY: Globally unique IDs establish membership. The exclusive list
        // borrow prevents another operation from removing the node concurrently.
        Some(unsafe { self.take_node(NonNull::from(frame.meta())) })
    }
}

/// A cursor that can mutate the linked list links.
///
/// The cursor points to either a frame or the "ghost" non-element. It points
/// to the "ghost" non-element when the cursor surpasses the back of the list.
pub struct CursorMut<'a, M>
where
    Link<M>: AnyFrameMeta,
{
    list: &'a mut LinkedList<M>,
    current: Option<NonNull<Link<M>>>,
}

impl<M> CursorMut<'_, M>
where
    Link<M>: AnyFrameMeta,
{
    /// Moves the cursor to the next frame towards the back.
    ///
    /// If the cursor is pointing to the "ghost" non-element then this will
    /// move it to the first element of the [`LinkedList`]. If it is pointing
    /// to the last element of the LinkedList then this will move it to the
    /// "ghost" non-element.
    pub fn move_next(&mut self) {
        self.current = match self.current {
            // SAFETY: The cursor is pointing to a valid element.
            Some(current) => unsafe { current.as_ref() }.next.get(),
            None => self.list.front,
        };
    }

    /// Moves the cursor to the previous frame towards the front.
    ///
    /// If the cursor is pointing to the "ghost" non-element then this will
    /// move it to the last element of the [`LinkedList`]. If it is pointing
    /// to the first element of the LinkedList then this will move it to the
    /// "ghost" non-element.
    pub fn move_prev(&mut self) {
        self.current = match self.current {
            // SAFETY: The cursor is pointing to a valid element.
            Some(current) => unsafe { current.as_ref() }.prev.get(),
            None => self.list.back,
        };
    }

    /// Gets the mutable reference to the current frame's metadata.
    pub fn current_meta(&mut self) -> Option<&mut M> {
        self.current.map(|current| {
            // SAFETY: `&mut self` ensures we have exclusive access to the
            // frame metadata.
            let link_mut = unsafe { &mut *current.as_ptr() };
            // We should not allow `&mut Link<M>` to modify the original links,
            // which would break the linked list. So we just return the
            // inner metadata `M`.
            &mut link_mut.meta
        })
    }

    /// Takes the current pointing frame out of the linked list.
    ///
    /// If successful, the frame is returned and the cursor is moved to the
    /// next frame. If the cursor is pointing to the back of the list then it
    /// is moved to the "ghost" non-element.
    pub fn take_current(&mut self) -> Option<UniqueFrame<Link<M>>> {
        let current = self.current?;

        self.move_next();
        // SAFETY: The cursor's node belongs to this list.
        Some(unsafe { self.list.take_node(current) })
    }

    /// Inserts a frame before the current frame.
    ///
    /// If the cursor is pointing at the "ghost" non-element then the new
    /// element is inserted at the back of the [`LinkedList`].
    pub fn insert_before(&mut self, mut frame: UniqueFrame<Link<M>>) {
        // The frame can't possibly be in any linked lists since the list will
        // own the frame so there can't be any unique pointers to it.
        debug_assert_eq!(frame.slot().in_list.load(Ordering::Relaxed), 0);
        frame
            .slot()
            .in_list
            .store(self.list.lazy_get_id(), Ordering::Relaxed);
        let node = NonNull::from(frame.meta_mut());
        // SAFETY: Unique ownership grants exclusive link access. The cursor's
        // current node, if present, belongs to the same list.
        unsafe { self.list.insert_node(node, self.current) };
        // Forget the frame to transfer the ownership to the list.
        let _ = frame.into_raw();
    }

    /// Provides a reference to the linked list.
    pub fn as_list(&self) -> &LinkedList<M> {
        &*self.list
    }
}

impl<M, F> Drop for LinkedList<M, F>
where
    Link<M>: AnyFrameMeta,
    F: FrameHandle<Link<M>>,
{
    fn drop(&mut self) {
        while self.pop_front().is_some() {}
    }
}

/// The metadata of linked list frames.
///
/// To allow other metadata to be customized, this type is a wrapper around the
/// actual metadata type `M`.
///
/// Linked list frames can be contained in a [`LinkedList`].
#[repr(C)]
pub struct Link<M> {
    next: Cell<Option<NonNull<Link<M>>>>,
    prev: Cell<Option<NonNull<Link<M>>>>,
    meta: M,
}

// SAFETY: `Link<M>` is `Send` if `M` is `Send` because we only access the
// links through a mutable reference to the list the frame belongs to.
// For shared frames, releasing and acquiring list membership synchronizes
// access to the links when the frame moves between lists.
unsafe impl<M: Send> Send for Link<M> {}

// SAFETY: `Link<M>` is `Sync` if `M` is `Sync` because its public interface
// only exposes the inner metadata `M`.
unsafe impl<M: Sync> Sync for Link<M> {}

impl<M: Debug> Debug for Link<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Link")
            .field("meta", &self.meta)
            .finish_non_exhaustive()
    }
}

impl<M> Deref for Link<M> {
    type Target = M;

    fn deref(&self) -> &Self::Target {
        &self.meta
    }
}

impl<M> DerefMut for Link<M> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.meta
    }
}

impl<M> Link<M> {
    /// Creates a new linked list metadata.
    pub const fn new(meta: M) -> Self {
        Self {
            next: Cell::new(None),
            prev: Cell::new(None),
            meta,
        }
    }
}

// SAFETY: If `M::on_drop` reads the page using the provided `VmReader`,
// the safety is upheld by the one who implements `AnyFrameMeta` for `M`.
unsafe impl<M> AnyFrameMeta for Link<M>
where
    M: AnyFrameMeta,
{
    fn on_drop(&mut self, reader: &mut crate::mm::VmReader<crate::mm::Infallible>) {
        self.meta.on_drop(reader);
    }

    fn is_untyped(&self) -> bool {
        self.meta.is_untyped()
    }
}

impl<M: AnyUFrameMeta> AnyUFrameMeta for Link<M> {}

// Private so only these two handle kinds can restore forgotten list references.
trait FrameHandle<M: AnyFrameMeta>: Sized {
    /// Restores a detached handle and releases its list membership.
    ///
    /// # Safety
    ///
    /// `paddr` must identify one forgotten `Self` handle with cleared links. The
    /// caller must not access the links after calling this method.
    unsafe fn restore(paddr: Paddr) -> Self;
}

impl<M: AnyFrameMeta> FrameHandle<M> for UniqueFrame<M> {
    unsafe fn restore(paddr: Paddr) -> Self {
        // SAFETY: The caller guarantees one forgotten unique handle.
        let frame = unsafe { UniqueFrame::from_raw(paddr) };
        frame.slot().in_list.store(0, Ordering::Relaxed);
        frame
    }
}

impl<M: AnyFrameMeta> FrameHandle<M> for Frame<M> {
    unsafe fn restore(paddr: Paddr) -> Self {
        // SAFETY: The caller guarantees one forgotten shared handle.
        let frame = unsafe { Frame::from_raw(paddr) };
        // Publish cleared links before another list can acquire membership.
        frame.slot().in_list.store(0, Ordering::Release);
        frame
    }
}

#[cfg(ktest)]
mod tests {
    use super::*;
    use crate::{
        mm::{FrameAllocOptions, HasPaddr},
        prelude::ktest,
    };

    fn new_frame() -> Frame<Link<()>> {
        FrameAllocOptions::new()
            .alloc_frame_with(Link::new(()))
            .unwrap()
    }

    #[ktest]
    fn shared_membership_is_exclusive() {
        let frame = new_frame();
        let mut first = SharedFrameList::new();
        let mut second = SharedFrameList::new();

        first.push_back(frame.clone()).unwrap();
        assert_eq!(frame.reference_count(), 2);
        assert!(first.push_back(frame.clone()).is_err());
        assert!(second.push_back(frame.clone()).is_err());
        assert!(second.remove(&frame).is_none());
        assert_eq!(frame.reference_count(), 2);

        let queued = first.pop_front().unwrap();
        assert!(first.is_empty());
        assert_eq!(frame.reference_count(), 2);
        second.push_back(queued).unwrap();
        drop(second.remove(&frame).unwrap());
        assert!(second.is_empty());
        assert_eq!(frame.reference_count(), 1);
    }

    #[ktest]
    fn shared_removal_preserves_order() {
        let frames = [new_frame(), new_frame(), new_frame(), new_frame()];
        let mut list = SharedFrameList::new();
        for frame in &frames {
            list.push_back(frame.clone()).unwrap();
        }

        assert_eq!(list.remove(&frames[1]).unwrap().paddr(), frames[1].paddr());
        assert_eq!(list.remove(&frames[3]).unwrap().paddr(), frames[3].paddr());
        assert_eq!(list.pop_front().unwrap().paddr(), frames[0].paddr());
        assert_eq!(list.pop_front().unwrap().paddr(), frames[2].paddr());
        assert!(list.pop_front().is_none());
        assert_eq!(list.size(), 0);

        // Removed nodes can be queued again, including former middle nodes.
        for frame in &frames {
            list.push_back(frame.clone()).unwrap();
        }
        for frame in &frames {
            assert_eq!(list.pop_front().unwrap().paddr(), frame.paddr());
        }
    }

    #[ktest]
    fn shared_drop_releases_membership_and_references() {
        let frame = new_frame();
        let mut list = SharedFrameList::new();
        list.push_back(frame.clone()).unwrap();
        drop(list);
        assert_eq!(frame.reference_count(), 1);

        let unique: UniqueFrame<_> = frame.try_into().unwrap();
        let mut unique_list = LinkedList::<()>::new();
        unique_list.push_back(unique);
        let frame = Frame::from(unique_list.pop_front().unwrap());
        let mut shared_list = SharedFrameList::new();
        shared_list.push_back(frame).unwrap();
        assert_eq!(shared_list.size(), 1);
    }
}
