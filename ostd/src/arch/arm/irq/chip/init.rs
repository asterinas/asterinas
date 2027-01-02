// SPDX-License-Identifier: MPL-2.0

//! Initialization of the interrupt controller.

use super::{IRQ_CHIP, IrqChip, gicv3::Gic};
use crate::{
    arch::boot::DEVICE_TREE,
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    io::{IO_MEM_BUILDER_CREATED, IoMemAllocatorBuilder},
    irq::{IRQ_CHIP_READY, LOCAL_IRQ_ENABLED},
    mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
};

/// A step that initializes the Generic Interrupt Controller (GIC).
pub(in crate::arch) struct InitIrqChip {
    pub(in crate::arch) io_mem_builder: IoMemAllocatorBuilder,
}

// SAFETY:
// 1. `run_once` looks for GICs in the device tree and maps I/O memory via the builder.
// 2. It sets `IRQ_CHIP` if a GIC is found. The variable is never cleared.
unsafe impl BootstrapStep for InitIrqChip {
    type Output = IoMemAllocatorBuilder;

    const NAME: &'static str = "arch::irq::chip::InitIrqChip";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        IO_MEM_BUILDER_CREATED,
    ];
    const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[IRQ_CHIP_READY];

    unsafe fn run_once(self) -> Self::Output {
        let Self { mut io_mem_builder } = self;

        let fdt = DEVICE_TREE.get().unwrap();
        let Some(gic) = Gic::from_fdt(fdt, &mut io_mem_builder) else {
            crate::error!("No supported GICs found (only GICv3 is supported now)");
            return io_mem_builder;
        };
        crate::info!("Found and initialized GICv3");

        IRQ_CHIP.call_once(|| IrqChip { gic });

        io_mem_builder
    }
}
