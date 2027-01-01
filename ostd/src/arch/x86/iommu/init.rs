// SPDX-License-Identifier: MPL-2.0

//! Initialization of the IOMMU.

use super::{IommuError, dma_remapping, interrupt_remapping, invalidate, registers};
use crate::{
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    io::{IO_MEM_BUILDER_CREATED, IoMemAllocatorBuilder},
    mm::{frame::allocator::FRAME_ALLOC_READY, heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
};

/// The IOMMU has been probed.
///
/// If it is present and supported, DMA and interrupt remapping are enabled.
pub(in crate::arch) const IOMMU_PROBED: Condition = Condition::global("arch::iommu::IOMMU_PROBED");

/// A step that initializes the IOMMU, if any.
pub(in crate::arch) struct InitIommu {
    pub(in crate::arch) io_mem_builder: IoMemAllocatorBuilder,
}

// SAFETY: `run_once` parses ACPI tables, maps I/O memory via the builder,
// and allocates page tables and an IRQ line.
// The IOMMU is never disabled after it is enabled.
unsafe impl BootstrapStep for InitIommu {
    type Output = IoMemAllocatorBuilder;

    const NAME: &'static str = "arch::iommu::InitIommu";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        FRAME_ALLOC_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        IO_MEM_BUILDER_CREATED,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[IOMMU_PROBED];

    unsafe fn run_once(self) -> Self::Output {
        let Self { io_mem_builder } = self;

        crate::arch::if_tdx_enabled!({
        } else {
            if let Err(err) = init_iommu(&io_mem_builder) {
                crate::warn!("initialization error: {:?}", err);
            }
        });

        io_mem_builder
    }
}

fn init_iommu(io_mem_builder: &IoMemAllocatorBuilder) -> Result<(), IommuError> {
    registers::init(io_mem_builder)?;
    invalidate::init();
    dma_remapping::init();
    interrupt_remapping::init();
    Ok(())
}
