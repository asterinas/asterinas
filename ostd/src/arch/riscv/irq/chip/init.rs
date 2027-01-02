// SPDX-License-Identifier: MPL-2.0

//! Initialization of the interrupt controller.

use super::{IRQ_CHIP, IrqChip};
use crate::{
    arch::{boot::DEVICE_TREE, irq::chip::plic::Plic},
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    io::{IO_MEM_BUILDER_CREATED, IoMemAllocatorBuilder},
    irq::{IRQ_CHIP_READY, LOCAL_IRQ_ENABLED, TRAP_HANDLING_READY},
    mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
    sync::SpinLock,
};

/// External interrupts are unmasked on the current CPU.
pub(in crate::arch) const EXTERNAL_IRQ_UNMASKED: Condition =
    Condition::per_cpu("arch::irq::chip::EXTERNAL_IRQ_UNMASKED");

/// A step that initializes the Platform-Level Interrupt Controller (PLIC) on the BSP.
pub(in crate::arch) struct InitIrqChipOnBsp {
    pub(in crate::arch) io_mem_builder: IoMemAllocatorBuilder,
}

// SAFETY:
// 1. `run_once` looks for PLICs in the device tree
//    and maps I/O memory via the builder.
//    It unmasks external interrupts,
//    so IRQs must be disabled unless they can be handled.
// 2. It sets `IRQ_CHIP`, which is never cleared.
unsafe impl BootstrapStep for InitIrqChipOnBsp {
    type Output = IoMemAllocatorBuilder;

    const NAME: &'static str = "arch::irq::chip::InitIrqChipOnBsp";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        TRAP_HANDLING_READY,
        IO_MEM_BUILDER_CREATED,
    ];
    const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[IRQ_CHIP_READY, EXTERNAL_IRQ_UNMASKED];

    unsafe fn run_once(self) -> Self::Output {
        let Self { io_mem_builder } = self;

        let device_tree = DEVICE_TREE.get().unwrap();
        let mut plics = Plic::from_fdt(device_tree, &io_mem_builder);
        plics.iter_mut().for_each(|plic| plic.init());
        IRQ_CHIP.call_once(|| IrqChip {
            plics: SpinLock::new(plics.into_boxed_slice()),
        });
        // SAFETY: Accessing the `sie` CSR to enable the external interrupt is safe
        // here because the trap handler is ready and can claim external interrupts,
        // and we ensure that only the external interrupt bit is set without
        // affecting other interrupt sources.
        unsafe { riscv::register::sie::set_sext() };

        io_mem_builder
    }
}

/// A step that initializes application-processor-specific PLIC state.
pub(in crate::arch) struct InitIrqChipOnAp;

// SAFETY: `run_once` unmasks external interrupts,
// so the trap handler and the PLIC must be ready.
unsafe impl BootstrapStep for InitIrqChipOnAp {
    type Output = ();

    const NAME: &'static str = "arch::irq::chip::InitIrqChipOnAp";
    const REQUIRED_CONDS: &'static [Condition] = &[TRAP_HANDLING_READY, IRQ_CHIP_READY];
    const WILL_ADD_CONDS: &'static [Condition] = &[EXTERNAL_IRQ_UNMASKED];

    unsafe fn run_once(self) {
        // SAFETY: Accessing the `sie` CSR to enable the external interrupt is safe
        // here due to the same reasons mentioned in `InitIrqChipOnBsp`.
        unsafe { riscv::register::sie::set_sext() };
    }
}
