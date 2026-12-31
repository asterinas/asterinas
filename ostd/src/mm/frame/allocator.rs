// SPDX-License-Identifier: MPL-2.0

//! The physical memory allocator.

use core::{alloc::Layout, ops::Range};

use align_ext::AlignExt;

#[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
use super::unaccepted;
use super::{
    Frame,
    meta::{self, AnyFrameMeta},
    segment::Segment,
};
use crate::{
    boot::memory_region::{self, MemoryRegion, MemoryRegionType},
    error::Error,
    impl_frame_meta_for,
    mm::{PAGE_SIZE, paddr_to_vaddr},
    prelude::*,
    util::ops,
};

/// Options for allocating physical memory frames.
pub struct FrameAllocOptions {
    zeroed: bool,
}

impl Default for FrameAllocOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameAllocOptions {
    /// Creates new options for allocating the specified number of frames.
    pub fn new() -> Self {
        Self { zeroed: true }
    }

    /// Sets whether the allocated frames should be initialized with zeros.
    ///
    /// If `zeroed` is `true`, the allocated frames are filled with zeros.
    /// If not, the allocated frames will contain sensitive data and the caller
    /// should clear them before sharing them with other components.
    ///
    /// By default, the frames are zero-initialized.
    pub fn zeroed(&mut self, zeroed: bool) -> &mut Self {
        self.zeroed = zeroed;
        self
    }

    /// Allocates a single untyped frame without metadata.
    pub fn alloc_frame(&self) -> Result<Frame<()>> {
        self.alloc_frame_with(())
    }

    /// Allocates a single frame with additional metadata.
    pub fn alloc_frame_with<M: AnyFrameMeta>(&self, metadata: M) -> Result<Frame<M>> {
        let frame = {
            let single_layout = Layout::from_size_align(PAGE_SIZE, PAGE_SIZE).unwrap();
            let paddr = alloc_usable_memory(single_layout)?;
            Frame::from_unused(paddr, metadata).unwrap()
        };

        if self.zeroed {
            let addr = paddr_to_vaddr(frame.paddr()) as *mut u8;
            // SAFETY: The newly allocated frame is guaranteed to be valid.
            unsafe { core::ptr::write_bytes(addr, 0, PAGE_SIZE) }
        }

        Ok(frame)
    }

    /// Allocates a contiguous range of untyped frames without metadata.
    pub fn alloc_segment(&self, nframes: usize) -> Result<Segment<()>> {
        self.alloc_segment_with(nframes, |_| ())
    }

    /// Allocates a contiguous range of frames with additional metadata.
    ///
    /// The returned [`Segment`] contains at least one frame. The method returns
    /// an error if the number of frames is zero.
    pub fn alloc_segment_with<M: AnyFrameMeta, F>(
        &self,
        nframes: usize,
        metadata_fn: F,
    ) -> Result<Segment<M>>
    where
        F: FnMut(Paddr) -> M,
    {
        if nframes == 0 {
            return Err(Error::InvalidArgs);
        }
        let segment = {
            let total_size = nframes * PAGE_SIZE;
            let layout = Layout::from_size_align(total_size, PAGE_SIZE).unwrap();
            let start = alloc_usable_memory(layout)?;
            Segment::from_unused(start..start + total_size, metadata_fn).unwrap()
        };

        if self.zeroed {
            let addr = paddr_to_vaddr(segment.paddr()) as *mut u8;
            // SAFETY: The newly allocated segment is guaranteed to be valid.
            unsafe { core::ptr::write_bytes(addr, 0, nframes * PAGE_SIZE) }
        }

        Ok(segment)
    }
}

/// The trait for the global frame allocator.
///
/// OSTD allows a customized frame allocator by the [`global_frame_allocator`]
/// attribute, which marks a static variable of this type.
///
/// The API mimics the standard Rust allocator API ([`GlobalAlloc`] and
/// [`global_allocator`]). However, this trait is much safer. Double free
/// or freeing in-use memory through this trait only messes up the allocator's
/// state rather than causing undefined behavior.
///
/// Whenever OSTD or other modules need to allocate or deallocate frames via
/// [`FrameAllocOptions`], they are forwarded to the global frame allocator.
/// It is not encouraged to call the global allocator directly.
///
/// [`global_frame_allocator`]: crate::global_frame_allocator
/// [`GlobalAlloc`]: core::alloc::GlobalAlloc
pub trait GlobalFrameAllocator: Sync {
    /// Allocates a contiguous range of frames.
    ///
    /// The caller guarantees that `layout.size()` is aligned to [`PAGE_SIZE`].
    ///
    /// When any of the allocated memory is not in use, OSTD returns them by
    /// calling [`GlobalFrameAllocator::dealloc`]. If multiple frames are
    /// allocated, they may be returned in any order with any number of calls.
    fn alloc(&self, layout: Layout) -> Option<Paddr>;

    /// Deallocates a contiguous range of frames.
    ///
    /// The caller guarantees that `addr` and `size` are both aligned to
    /// [`PAGE_SIZE`]. The deallocated memory should always be allocated by
    /// [`GlobalFrameAllocator::alloc`]. However, if
    /// [`GlobalFrameAllocator::alloc`] returns multiple frames, it is possible
    /// that some of them are deallocated before others. The deallocated memory
    /// must never overlap with any memory that is already deallocated or
    /// added, without being allocated in between.
    ///
    /// The deallocated memory can be uninitialized.
    fn dealloc(&self, addr: Paddr, size: usize);

    /// Adds a contiguous range of frames to the allocator.
    ///
    /// The memory being added must never overlap with any memory that was
    /// added before.
    ///
    /// The added memory can be uninitialized.
    fn add_free_memory(&self, addr: Paddr, size: usize);
}

unsafe extern "Rust" {
    /// The global frame allocator's reference exported by
    /// [`crate::global_frame_allocator`].
    static __GLOBAL_FRAME_ALLOCATOR_REF: &'static dyn GlobalFrameAllocator;
}

pub(super) fn get_global_frame_allocator() -> &'static dyn GlobalFrameAllocator {
    // SAFETY: The global frame allocator is set up correctly with the
    // `global_frame_allocator` attribute. If they use safe code only, the
    // up-call is safe.
    unsafe { __GLOBAL_FRAME_ALLOCATOR_REF }
}

fn alloc_usable_memory(layout: Layout) -> Result<Paddr> {
    let allocator = get_global_frame_allocator();
    let paddr = allocator.alloc(layout).ok_or(Error::NoMemory)?;

    #[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
    crate::if_tdx_enabled!({
        unaccepted::ensure_accepted(paddr..paddr + layout.size());
    });

    Ok(paddr)
}

/// Initializes the global frame allocator.
///
/// # Safety
///
/// This function should be called only once.
pub(crate) unsafe fn init() {
    // Retire the early allocator.
    let allocator = EARLY_ALLOCATOR.lock().take().unwrap();
    #[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
    let deferred = crate::if_tdx_enabled!({
        unaccepted::eager_acceptance_range()
    } else {
        None
    });
    #[cfg(not(all(target_arch = "x86_64", feature = "cvm_guest")))]
    let deferred = None;

    let excluded = deferred.clone().unwrap_or_default();
    publish_free_regions(
        allocator
            .free_regions()
            .flat_map(|r| ops::range_difference(&r, &excluded)),
    );

    // Early allocations are disabled after metadata initialization. Keep
    // the records in the same storage until eager acceptance finishes.
    #[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
    if deferred.is_some() {
        *EARLY_ALLOCATOR.lock() = Some(allocator);
    }
}

#[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
pub(super) fn publish_deferred_memory(deferred: Range<Paddr>) {
    let allocator = EARLY_ALLOCATOR.lock().take().unwrap();
    publish_free_regions(
        allocator
            .free_regions()
            .filter_map(|r| ops::range_intersection(&r, &deferred)),
    );
}

fn publish_free_regions(ranges: impl Iterator<Item = Range<Paddr>>) {
    for range in ranges {
        crate::info!("Adding free frames to the allocator: {:x?}", range);
        get_global_frame_allocator().add_free_memory(range.start, range.len());
    }
}

// The normalized boot map merges adjacent usable regions. A page-aligned
// allocation can split at most one region at the initial mapping boundary.
const MAX_EARLY_REGIONS: usize = memory_region::MAX_REGIONS.div_ceil(2) + 1;

/// An allocator in the early boot phase when frame metadata is not available.
pub(super) struct EarlyFrameAllocator {
    regions: [EarlyRegion; MAX_EARLY_REGIONS],
    len: usize,
    // The physical address range not covered by the boot linear mapping.
    // On x86_64, this range shrinks as the linear mapping grows downwards.
    unmapped: Range<Paddr>,
}

/// A usable region consists of a free prefix and an allocated suffix.
#[derive(Clone, Copy, Default)]
struct EarlyRegion {
    start: Paddr,
    free_end: Paddr,
    end: Paddr,
}

/// The global frame allocator in the early boot phase.
///
/// It is used to allocate frames before the frame metadata is initialized.
/// The allocated frames are not tracked by the frame metadata. After the
/// metadata is initialized with [`super::meta::init`], the frames are tracked
/// with metadata. Allocation stops, but TDX can still query the free ranges.
///
/// This is protected by the [`spin::Mutex`] rather than [`crate::sync::SpinLock`]
/// since the latter uses CPU-local storage, which isn't available in the early
/// boot phase. So we must make sure that no interrupts are enabled when using
/// this allocator.
pub(super) static EARLY_ALLOCATOR: spin::Mutex<Option<EarlyFrameAllocator>> =
    spin::Mutex::new(None);

impl EarlyFrameAllocator {
    /// Creates an early frame allocator from the normalized boot memory map.
    ///
    /// `limit` is the exclusive end of the initial boot linear mapping.
    pub(crate) fn new(regions: &[MemoryRegion], limit: Paddr) -> Self {
        let mut allocator = Self {
            regions: [EarlyRegion::default(); MAX_EARLY_REGIONS],
            len: 0,
            unmapped: limit..Paddr::MAX,
        };
        for region in regions
            .iter()
            .filter(|r| r.typ() == MemoryRegionType::Usable)
        {
            allocator.regions[allocator.len] = EarlyRegion {
                start: region.base(),
                free_end: region.end(),
                end: region.end(),
            };
            allocator.len += 1;
        }
        allocator
    }

    /// Allocates contiguous frames at the highest aligned address that fits
    /// within the current linear mapping.
    pub(super) fn alloc(&mut self, layout: Layout) -> Option<Paddr> {
        let size = layout.size().checked_next_multiple_of(PAGE_SIZE)?;
        let align = layout.align().max(PAGE_SIZE);
        for i in (0..self.len).rev() {
            let region = self.regions[i];
            let free = region.start..region.free_end;
            // A region can have mapped memory on both sides of the gap.
            let start = ops::range_difference(&free, &self.unmapped)
                .filter_map(|mapped| {
                    let start = mapped.end.checked_sub(size)?.align_down(align);
                    (start >= mapped.start).then_some(start)
                })
                .last();
            let Some(start) = start else { continue };

            // Preserve any higher frames skipped due to alignment or the
            // mapping boundary, including frames that will be mapped later.
            let end = start + size;
            if end < region.free_end {
                if self.len == self.regions.len() {
                    continue;
                }
                self.regions.copy_within(i..self.len, i + 1);
                self.len += 1;
                self.regions[i + 1].start = end;
                self.regions[i].end = end;
            }
            self.regions[i].free_end = start;
            return Some(start);
        }
        None
    }

    pub(super) fn allocated_regions(&self) -> impl Iterator<Item = Range<Paddr>> {
        self.regions[..self.len]
            .iter()
            .filter_map(|r| (r.free_end < r.end).then_some(r.free_end..r.end))
    }

    fn free_regions(&self) -> impl Iterator<Item = Range<Paddr>> {
        self.regions[..self.len]
            .iter()
            .filter_map(|r| (r.start < r.free_end).then_some(r.start..r.free_end))
    }
}

/// Metadata for frames allocated in the early boot phase.
///
/// Frames allocated with [`early_alloc`] are not immediately tracked with
/// frame metadata. But [`super::meta::init`] will track them later.
#[derive(Debug)]
pub(crate) struct EarlyAllocatedFrameMeta;

impl_frame_meta_for!(EarlyAllocatedFrameMeta);

/// Allocates a contiguous range of frames in the early boot phase.
///
/// The early allocated frames will not be reclaimable, until the metadata is
/// initialized by [`super::meta::init`]. Then we can use [`Frame::from_raw`]
/// to free the frames.
///
/// # Panics
///
/// This function panics if:
///  - it is called before [`init_early_allocator`],
///  - or after frame metadata has been initialized.
pub(crate) fn early_alloc(layout: Layout) -> Option<Paddr> {
    assert!(!meta::is_initialized());
    let paddr = EARLY_ALLOCATOR.lock().as_mut().unwrap().alloc(layout)?;

    #[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
    crate::if_tdx_enabled!({
        unaccepted::ensure_accepted(paddr..paddr + layout.size());
    });

    Some(paddr)
}

/// Initializes the early frame allocator.
///
/// [`early_alloc`] can be used from this point until [`init`].
///
/// # Safety
///
/// This function should be called only once after the memory regions are ready.
pub(crate) unsafe fn init_early_allocator() {
    let regions = &crate::boot::EARLY_INFO.get().unwrap().memory_regions;
    *EARLY_ALLOCATOR.lock() = Some(EarlyFrameAllocator::new(regions, BOOT_MAPPING_END));
}

/// End of the initial linear mapping set up in each architecture's `bsp_boot.S`.
pub(super) const BOOT_MAPPING_END: Paddr = if cfg!(target_arch = "x86_64") {
    4 << 30
} else if cfg!(target_arch = "loongarch64") {
    // The direct mapping window covers all physical memory.
    Paddr::MAX
} else if cfg!(all(target_arch = "riscv64", feature = "riscv_sv39_mode")) {
    128 << 30
} else {
    // RISC-V Sv48 and AArch64.
    512 << 30
};

#[cfg(target_arch = "x86_64")]
pub(super) fn extend_linear_mapping(start: Paddr) {
    EARLY_ALLOCATOR.lock().as_mut().unwrap().unmapped.end = start;
}

#[cfg(ktest)]
mod test {
    use super::*;

    #[ktest]
    fn alloc_dealloc() {
        // Here we allocate and deallocate frames in random orders to test the allocator.
        // We expect the test to fail if the underlying implementation panics.
        let single_options = FrameAllocOptions::new();
        let mut contiguous_options = FrameAllocOptions::new();
        contiguous_options.zeroed(false);
        let mut remember_vec = Vec::new();
        for _ in 0..10 {
            for i in 0..10 {
                let single_frame = single_options.alloc_frame().unwrap();
                if i % 3 == 0 {
                    remember_vec.push(single_frame);
                }
            }
            let contiguous_segment = contiguous_options.alloc_segment(10).unwrap();
            drop(contiguous_segment);
            remember_vec.pop();
        }
    }

    fn usable_region(range: Range<Paddr>) -> MemoryRegion {
        MemoryRegion::new(range.start, range.len(), MemoryRegionType::Usable)
    }

    #[ktest]
    fn early_alloc_uses_smaller_regions() {
        // In #4643, metadata left only two pages in the largest region,
        // but mapping it required three more pages for page tables.
        let regions = [
            usable_region(PAGE_SIZE..3 * PAGE_SIZE),
            MemoryRegion::new(3 * PAGE_SIZE, PAGE_SIZE, MemoryRegionType::Reserved),
            usable_region(4 * PAGE_SIZE..9 * PAGE_SIZE),
        ];
        let mut allocator = EarlyFrameAllocator::new(&regions, BOOT_MAPPING_END);
        let metadata = Layout::from_size_align(3 * PAGE_SIZE, PAGE_SIZE).unwrap();
        let page = Layout::from_size_align(PAGE_SIZE, PAGE_SIZE).unwrap();
        assert_eq!(allocator.alloc(metadata), Some(6 * PAGE_SIZE));
        assert_eq!(allocator.alloc(page), Some(5 * PAGE_SIZE));
        assert_eq!(allocator.alloc(page), Some(4 * PAGE_SIZE));
        assert_eq!(allocator.alloc(page), Some(2 * PAGE_SIZE));

        let mut allocated = allocator.allocated_regions();
        assert_eq!(allocated.next(), Some(2 * PAGE_SIZE..3 * PAGE_SIZE));
        assert_eq!(allocated.next(), Some(4 * PAGE_SIZE..9 * PAGE_SIZE));
        assert_eq!(allocated.next(), None);

        let mut free = allocator.free_regions();
        assert_eq!(free.next(), Some(PAGE_SIZE..2 * PAGE_SIZE));
        assert_eq!(free.next(), None);
    }

    #[ktest]
    fn early_alloc_uses_highest_mapped_frames() {
        let regions = [
            usable_region(PAGE_SIZE..5 * PAGE_SIZE),
            usable_region(6 * PAGE_SIZE..12 * PAGE_SIZE),
        ];
        let mut allocator = EarlyFrameAllocator::new(&regions, 8 * PAGE_SIZE);
        let page = Layout::from_size_align(PAGE_SIZE, PAGE_SIZE).unwrap();
        let pair = Layout::from_size_align(2 * PAGE_SIZE, PAGE_SIZE).unwrap();

        assert_eq!(allocator.alloc(page), Some(7 * PAGE_SIZE));
        allocator.unmapped.end = 11 * PAGE_SIZE;
        assert_eq!(allocator.alloc(pair), Some(3 * PAGE_SIZE));
        assert_eq!(allocator.alloc(page), Some(11 * PAGE_SIZE));

        allocator.unmapped.end = 8 * PAGE_SIZE;
        // A stronger alignment leaves two free pages above the allocation.
        let aligned = Layout::from_size_align(PAGE_SIZE, 4 * PAGE_SIZE).unwrap();
        assert_eq!(allocator.alloc(aligned), Some(8 * PAGE_SIZE));
        assert_eq!(allocator.alloc(pair), Some(9 * PAGE_SIZE));
        assert_eq!(allocator.alloc(page), Some(6 * PAGE_SIZE));
        assert_eq!(allocator.alloc(pair), Some(PAGE_SIZE));
        assert_eq!(allocator.alloc(page), None);
    }
}
