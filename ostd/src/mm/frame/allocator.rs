// SPDX-License-Identifier: MPL-2.0

//! The physical memory allocator.

use core::{alloc::Layout, ops::Range};

use align_ext::AlignExt;

pub(crate) use self::init::{
    EARLY_FRAME_ALLOC_READY, FRAME_ALLOC_READY, InitEarlyFrameAllocator, InitFrameAllocator,
};
#[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
use super::unaccepted;
use super::{Frame, meta::AnyFrameMeta, segment::Segment};
use crate::{
    boot::memory_region::MemoryRegionType,
    error::Error,
    impl_frame_meta_for,
    mm::{PAGE_SIZE, paddr_to_vaddr},
    prelude::*,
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

#[cfg(ktest)]
#[ktest(expect_redundant_test_prefix)]
fn test_alloc_dealloc() {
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

/// An allocator in the early boot phase when frame metadata is not available.
pub(super) struct EarlyFrameAllocator {
    // We need to allocate from under 4G first since the linear mapping for
    // the higher region is not constructed yet.
    under_4g_range: Range<Paddr>,
    under_4g_end: Paddr,

    // And also sometimes 4G is not enough for early phase. This, if not `0..0`,
    // is the largest region above 4G.
    max_range: Range<Paddr>,
    max_end: Paddr,
}

/// The global frame allocator in the early boot phase.
///
/// It is used to allocate frames before the frame metadata is initialized.
/// The allocated frames are not tracked by the frame metadata. After the
/// metadata is initialized with [`InitFrameMetadata`], the frames are tracked
/// with metadata and the early allocator is no longer used.
///
/// This is protected by the [`spin::Mutex`] rather than [`crate::sync::SpinLock`]
/// since the latter uses CPU-local storage, which isn't available in the early
/// boot phase. So we must make sure that no interrupts are enabled when using
/// this allocator.
///
/// [`InitFrameMetadata`]: super::meta::InitFrameMetadata
pub(super) static EARLY_ALLOCATOR: spin::Mutex<Option<EarlyFrameAllocator>> =
    spin::Mutex::new(None);

impl EarlyFrameAllocator {
    /// Creates a new early frame allocator.
    ///
    /// It uses at most 2 regions, the first is the maximum usable region below
    /// 4 GiB. The other is the maximum usable region above 4 GiB and is only
    /// usable when linear mapping is constructed.
    pub(crate) fn new() -> Self {
        let regions = &crate::boot::EARLY_INFO.get().unwrap().memory_regions;

        let mut under_4g_range = 0..0;
        let mut max_range = 0..0;
        for region in regions.iter() {
            if region.typ() != MemoryRegionType::Usable {
                continue;
            }
            const PADDR4G: Paddr = 0x1_0000_0000;
            if region.base() < PADDR4G {
                let range = region.base()..region.end().min(PADDR4G);
                if range.len() > under_4g_range.len() {
                    under_4g_range = range;
                }
            }
            if region.end() >= PADDR4G {
                let range = region.base().max(PADDR4G)..region.end();
                if range.len() > max_range.len() {
                    max_range = range;
                }
            }
        }

        crate::debug!(
            "Early frame allocator (below 4G) at: {:#x?}",
            under_4g_range
        );
        if !max_range.is_empty() {
            crate::debug!("Early frame allocator (above 4G) at: {:#x?}", max_range);
        }

        Self {
            under_4g_range: under_4g_range.clone(),
            under_4g_end: under_4g_range.start,
            max_range: max_range.clone(),
            max_end: max_range.start,
        }
    }

    /// Allocates a contiguous range of frames.
    pub(super) fn alloc(&mut self, layout: Layout) -> Option<Paddr> {
        let size = layout.size().align_up(PAGE_SIZE);
        let align = layout.align().max(PAGE_SIZE);

        for (tail, end) in [
            (&mut self.under_4g_end, self.under_4g_range.end),
            (&mut self.max_end, self.max_range.end),
        ] {
            let allocated = tail.align_up(align);
            if let Some(allocated_end) = allocated.checked_add(size)
                && allocated_end <= end
            {
                *tail = allocated_end;
                return Some(allocated);
            }
        }

        None
    }

    pub(super) fn allocated_regions(&self) -> [Range<Paddr>; 2] {
        [
            self.under_4g_range.start..self.under_4g_end,
            self.max_range.start..self.max_end,
        ]
    }
}

/// Metadata for frames allocated in the early boot phase.
///
/// Frames allocated with [`early_alloc`] are not immediately tracked with frame metadata.
/// But [`InitFrameMetadata`] will track them later.
///
/// [`InitFrameMetadata`]: super::meta::InitFrameMetadata
#[derive(Debug)]
pub(crate) struct EarlyAllocatedFrameMeta;

impl_frame_meta_for!(EarlyAllocatedFrameMeta);

/// Allocates a contiguous range of frames in the early boot phase.
///
/// The early allocated frames will not be reclaimable, until the metadata is
/// initialized by [`InitFrameMetadata`]. Then we can use [`Frame::from_raw`]
/// to free the frames.
///
/// This function can only be used when [`EARLY_FRAME_ALLOC_READY`] holds.
///
/// # Panics
///
/// This function panics if:
///  - it is called before [`InitEarlyFrameAllocator`],
///  - or if is called after [`InitFrameAllocator`].
///
/// [`InitFrameMetadata`]: super::meta::InitFrameMetadata
pub(crate) fn early_alloc(layout: Layout) -> Option<Paddr> {
    let mut early_allocator = EARLY_ALLOCATOR.lock();
    let paddr = early_allocator.as_mut().unwrap().alloc(layout)?;

    #[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
    crate::if_tdx_enabled!({
        unaccepted::ensure_accepted(paddr..paddr + layout.size());
    });

    Some(paddr)
}

mod init {
    use super::{EARLY_ALLOCATOR, EarlyFrameAllocator, get_global_frame_allocator};
    #[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
    use crate::mm::frame::unaccepted;
    use crate::{
        boot::{EARLY_BOOT_INFO_READY, memory_region::MemoryRegionType},
        bootstrap::{BootstrapStep, Condition},
        cpu::{CPU_COUNT_READY, CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
        irq::LOCAL_IRQ_ENABLED,
        mm::{PAGE_SIZE, frame::meta::FRAME_METADATA_READY, heap::HEAP_READY},
        util::ops::range_difference,
    };

    /// The global frame allocator is ready, so [`FrameAllocOptions`] can be used.
    ///
    /// To allocate frames on a CPU,
    /// [`CPU_LOCAL_READY`] and [`CPU_FEATURES_ENABLED`] must also hold on the CPU.
    ///
    /// If the kernel page table is not active, an allocated frame may be out of the linear mapping
    /// (see [`FRAME_METADATA_READY`]).
    /// In that case, accessing the frame is an unrecoverable fault.
    ///
    /// [`FrameAllocOptions`]: super::FrameAllocOptions
    pub(crate) const FRAME_ALLOC_READY: Condition =
        Condition::global("mm::frame::allocator::FRAME_ALLOC_READY");

    /// A step that initializes the global frame allocator.
    ///
    /// This step retires the early allocator
    /// and adds the remaining usable frames to the global frame allocator.
    /// The global heap allocator becomes ready as well because it is backed by frames.
    pub(crate) struct InitFrameAllocator;

    // SAFETY:
    // 1. `run_once` calls the global frame allocator injected by the OSTD user,
    //    which may do anything that a frame allocator can reasonably do at this point,
    //    including accessing CPU-local variables.
    // 2. The global frame allocator can serve allocations after the frames are added,
    //    and so can the global heap allocator.
    unsafe impl BootstrapStep for InitFrameAllocator {
        type Output = ();

        const NAME: &'static str = "mm::frame::allocator::InitFrameAllocator";
        const REQUIRED_CONDS: &'static [Condition] = &[
            EARLY_BOOT_INFO_READY,
            CPU_FEATURES_ENABLED,
            CPU_LOCAL_READY,
            CPU_COUNT_READY,
            FRAME_METADATA_READY,
        ];
        const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
        const WILL_ADD_CONDS: &'static [Condition] = &[FRAME_ALLOC_READY, HEAP_READY];

        unsafe fn run_once(self) {
            // Retire the early allocator.
            let early_allocator = EARLY_ALLOCATOR.lock().take().unwrap();
            let early_allocated_ranges = early_allocator.allocated_regions();

            #[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
            let unaccepted_range = crate::if_tdx_enabled!({
                unaccepted::init_unaccepted_memory_state(&early_allocated_ranges)
            } else {
                0..0
            });
            #[cfg(not(all(target_arch = "x86_64", feature = "cvm_guest")))]
            let unaccepted_range = 0..0;

            let regions = &crate::boot::EARLY_INFO.get().unwrap().memory_regions;
            let [range_1, range_2] = &early_allocated_ranges;

            for region in regions
                .iter()
                .filter(|region| region.typ() == MemoryRegionType::Usable)
            {
                debug_assert!(region.base().is_multiple_of(PAGE_SIZE));
                debug_assert!(region.len().is_multiple_of(PAGE_SIZE));

                let region_range = region.base()..region.end();
                for free_range in range_difference(&region_range, range_1)
                    .flat_map(|range| range_difference(&range, range_2))
                    .flat_map(|range| range_difference(&range, &unaccepted_range))
                {
                    crate::info!("Adding free frames to the allocator: {:x?}", free_range);
                    get_global_frame_allocator()
                        .add_free_memory(free_range.start, free_range.len());
                }
            }
        }
    }

    /// The early frame allocator is ready, so [`early_alloc`] can be used.
    ///
    /// The allocator must be used with IRQs disabled.
    ///
    /// This condition is removed by [`InitFrameMetadata`],
    /// which starts to track the frames that have been allocated by then.
    /// Frames allocated later would not be tracked.
    ///
    /// [`InitFrameMetadata`]: crate::mm::frame::meta::InitFrameMetadata
    /// [`early_alloc`]: super::early_alloc
    //
    // FIXME: On x86-64, the boot page table only maps the first 4 GiB of the physical memory until
    // `InitFrameMetadata` extends the mapping. If the memory below 4 GiB is exhausted before that,
    // the allocated frames are not in the linear mapping.
    pub(crate) const EARLY_FRAME_ALLOC_READY: Condition =
        Condition::global("mm::frame::allocator::EARLY_FRAME_ALLOC_READY");

    /// A step that initializes the early frame allocator.
    ///
    /// After this step, [`early_alloc`] can be used until [`InitFrameMetadata`] runs.
    ///
    /// [`InitFrameMetadata`]: crate::mm::frame::meta::InitFrameMetadata
    /// [`early_alloc`]: super::early_alloc
    pub(crate) struct InitEarlyFrameAllocator;

    // SAFETY: `run_once` picks memory regions from the early boot information.
    // The early frame allocator is not retired until `EARLY_FRAME_ALLOC_READY` is removed.
    unsafe impl BootstrapStep for InitEarlyFrameAllocator {
        type Output = ();

        const NAME: &'static str = "mm::frame::allocator::InitEarlyFrameAllocator";
        const REQUIRED_CONDS: &'static [Condition] = &[EARLY_BOOT_INFO_READY];
        const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
        const WILL_ADD_CONDS: &'static [Condition] = &[EARLY_FRAME_ALLOC_READY];

        unsafe fn run_once(self) {
            let mut early_allocator = EARLY_ALLOCATOR.lock();
            *early_allocator = Some(EarlyFrameAllocator::new());
        }
    }
}
