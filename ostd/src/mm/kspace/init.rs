// SPDX-License-Identifier: MPL-2.0

//! Initialization of the kernel address space.

use core::ops::Range;

use super::{
    KERNEL_PAGE_TABLE, KernelPtConfig, LINEAR_MAPPING_BASE_VADDR, MappedItem, kernel_loaded_offset,
};
use crate::{
    arch::mm::PagingConsts,
    boot::{EARLY_BOOT_INFO_READY, memory_region::MemoryRegionType},
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    info,
    mm::{
        Paddr,
        frame::{
            allocator::FRAME_ALLOC_READY,
            meta::{FRAME_METADATA_READY, mapping},
        },
        page_prop::{CachePolicy, PageFlags, PageProperty, PrivilegedPageFlags},
        page_table::{PageTable, boot_pt::BOOT_PAGE_TABLE_IN_USE, largest_pages, max_page_level},
    },
    task::disable_preempt,
};

/// The kernel page table is built, but is not necessarily active on any CPU.
///
/// It maps the kernel image, all physical memory (via the linear mapping), and the frame metadata.
/// On LoongArch, the first two are covered by a direct mapping window instead.
pub(crate) const KERNEL_PAGE_TABLE_READY: Condition =
    Condition::global("mm::kspace::KERNEL_PAGE_TABLE_READY");

/// A step that builds the kernel page table.
pub(crate) struct InitKernelPageTable {
    meta_pages: Range<Paddr>,
}

impl InitKernelPageTable {
    /// Creates the step.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `meta_pages` are the output of [`InitFrameMetadata`].
    ///
    /// [`InitFrameMetadata`]: crate::mm::frame::meta::InitFrameMetadata
    pub(crate) unsafe fn new(meta_pages: Range<Paddr>) -> Self {
        Self { meta_pages }
    }
}

// SAFETY: `run_once` allocates page table nodes and locks them with preemption disabled.
// It maps the metadata pages, which are correct (guaranteed by the caller of `new`).
// It sets `KERNEL_PAGE_TABLE`, which is never cleared.
unsafe impl BootstrapStep for InitKernelPageTable {
    type Output = ();

    const NAME: &'static str = "mm::kspace::InitKernelPageTable";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        FRAME_METADATA_READY,
        FRAME_ALLOC_READY,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[KERNEL_PAGE_TABLE_READY];

    unsafe fn run_once(self) {
        let Self { meta_pages } = self;

        info!("Initializing the kernel page table");

        // Start to initialize the kernel page table.
        let kpt = PageTable::<KernelPtConfig>::new_kernel_page_table();
        let preempt_guard = disable_preempt();

        // In LoongArch64, we don't need to do linear mappings for the kernel because of DMW0.
        #[cfg(not(target_arch = "loongarch64"))]
        // Do linear mappings for the kernel.
        {
            let max_paddr = crate::mm::frame::max_paddr();
            let from = LINEAR_MAPPING_BASE_VADDR..LINEAR_MAPPING_BASE_VADDR + max_paddr;
            let prop = PageProperty {
                flags: PageFlags::RW,
                cache: CachePolicy::Writeback,
                priv_flags: PrivilegedPageFlags::GLOBAL,
            };
            let min_level = max_page_level::<KernelPtConfig>(from.len());
            let mut cursor = kpt
                .cursor_mut_with_min_level(&preempt_guard, &from, min_level)
                .unwrap();
            for (pa, level) in largest_pages::<KernelPtConfig>(from.start, 0, max_paddr) {
                // SAFETY: It is safe to have the linear mapping because accessing memory via it
                // is unsafe, and the mapping is not executable.
                unsafe { cursor.map(MappedItem::Untracked(pa, level, prop)) };
            }
        }

        // Map the metadata pages.
        {
            let start_va = mapping::frame_to_meta::<PagingConsts>(crate::mm::frame::min_paddr());
            let from = start_va..start_va + meta_pages.len();
            let prop = PageProperty {
                flags: PageFlags::RW,
                cache: CachePolicy::Writeback,
                priv_flags: PrivilegedPageFlags::GLOBAL,
            };
            let min_level = max_page_level::<KernelPtConfig>(from.len());
            let mut cursor = kpt
                .cursor_mut_with_min_level(&preempt_guard, &from, min_level)
                .unwrap();
            // We use untracked mapping so that we can benefit from huge pages.
            // We won't unmap them anyway, so there's no leaking problem yet.
            for (pa, level) in
                largest_pages::<KernelPtConfig>(from.start, meta_pages.start, meta_pages.len())
            {
                // SAFETY: The metadata pages are never freed. They are mapped at the same
                // address with the same properties as in the boot page table.
                unsafe { cursor.map(MappedItem::Untracked(pa, level, prop)) };
            }
        }

        // In LoongArch64, we don't need to do linear mappings for the kernel code because of DMW0.
        #[cfg(not(target_arch = "loongarch64"))]
        // Map for the kernel code itself.
        // TODO: set separated permissions for each segments in the kernel.
        {
            let regions = &crate::boot::EARLY_INFO.get().unwrap().memory_regions;
            let region = regions
                .iter()
                .find(|r| r.typ() == MemoryRegionType::Kernel)
                .unwrap();
            let offset = kernel_loaded_offset();
            let from = region.base() + offset..region.end() + offset;
            let prop = PageProperty {
                flags: PageFlags::RWX,
                cache: CachePolicy::Writeback,
                priv_flags: PrivilegedPageFlags::GLOBAL,
            };
            let min_level = max_page_level::<KernelPtConfig>(from.len());
            let mut cursor = kpt
                .cursor_mut_with_min_level(&preempt_guard, &from, min_level)
                .unwrap();
            for (pa, level) in
                largest_pages::<KernelPtConfig>(from.start, region.base(), from.len())
            {
                // SAFETY: The kernel image is never freed. It is mapped at the same address
                // as in the boot page table.
                unsafe { cursor.map(MappedItem::Untracked(pa, level, prop)) };
            }
        }

        KERNEL_PAGE_TABLE.call_once(|| kpt);
    }
}

/// The kernel page table or a page table derived from it is active on the current CPU.
///
/// So kernel virtual areas such as those for MMIO can be mapped and accessed.
/// Symbols in the boot sections can no longer be accessed without manual address translation.
pub(crate) const KERNEL_PAGE_TABLE_ACTIVE: Condition =
    Condition::per_cpu("mm::kspace::KERNEL_PAGE_TABLE_ACTIVE");

/// A step that activates the kernel page table on the current CPU.
///
/// All address translation of symbols in the boot sections must be manually
/// done from now on.
pub(crate) struct ActivateKernelPageTable;

// SAFETY: `run_once` activates the kernel page table, which contains non-executable pages.
// The boot page table, which was active, must still be alive.
// It will not be activated again.
unsafe impl BootstrapStep for ActivateKernelPageTable {
    type Output = ();

    const NAME: &'static str = "mm::kspace::ActivateKernelPageTable";
    const REQUIRED_CONDS: &'static [Condition] = &[
        CPU_FEATURES_ENABLED,
        BOOT_PAGE_TABLE_IN_USE,
        KERNEL_PAGE_TABLE_READY,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[KERNEL_PAGE_TABLE_ACTIVE];

    unsafe fn run_once(self) {
        let kpt = KERNEL_PAGE_TABLE
            .get()
            .expect("The kernel page table is not initialized yet");
        // SAFETY:
        // 1. This is the first activation on this CPU, where the boot page table is active.
        // 2. `KERNEL_PAGE_TABLE_READY` ensures that the kernel image, the linear mapping,
        //    and the metadata are mapped at the same addresses as in the boot page table.
        unsafe { kpt.first_activate_unchecked() };
        crate::arch::mm::tlb_flush_all_including_global();
    }
}
