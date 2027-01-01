// SPDX-License-Identifier: MPL-2.0

//! Initialization of trap handling and local IRQs.

use crate::{
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    mm::kspace::KERNEL_PAGE_TABLE_ACTIVE,
};

/// Trap handling is ready on the current CPU.
///
/// So exceptions can be handled.
/// Interrupts can also be handled if [`IRQ_CHIP_READY`] holds.
pub(crate) const TRAP_HANDLING_READY: Condition = Condition::per_cpu("irq::TRAP_HANDLING_READY");

/// The interrupt controllers of the system are ready.
///
/// So interrupts from the controllers can be claimed and acknowledged,
/// and [`IrqLine`]s can be mapped to interrupt sources.
///
/// This is trivially true if no supported controllers are found,
/// which AArch64 and RISC-V tolerate.
///
/// [`IrqLine`]: super::IrqLine
pub(crate) const IRQ_CHIP_READY: Condition = Condition::global("irq::IRQ_CHIP_READY");

/// Local IRQs are enabled on the current CPU, so interrupts may arrive at any time.
///
/// If this condition does not hold, IRQs are disabled between the steps.
/// But a step may still enable them temporarily.
pub(crate) const LOCAL_IRQ_ENABLED: Condition = Condition::per_cpu("irq::LOCAL_IRQ_ENABLED");

/// A step that initializes trap handling on the current CPU.
pub(crate) struct InitTrapHandling;

// SAFETY:
// 1. `run_once` sets up the CPU-local state for trap handling.
//    This must be done with IRQs disabled.
// 2. The trap handlers are never changed after they are set up.
unsafe impl BootstrapStep for InitTrapHandling {
    type Output = ();

    const NAME: &'static str = "irq::InitTrapHandling";
    const REQUIRED_CONDS: &'static [Condition] = &[CPU_FEATURES_ENABLED, CPU_LOCAL_READY];
    const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[TRAP_HANDLING_READY];

    unsafe fn run_once(self) {
        // SAFETY: This is called only once on this CPU.
        // It is before any trap can occur because IRQs are disabled
        // and no prior steps cause exceptions
        // (except for TLB refills on LoongArch, which have a separate entry point).
        unsafe { crate::arch::trap::init_on_cpu() };
    }
}

/// A step that enables local IRQs on the current CPU.
pub(crate) struct EnableLocalIrq;

// SAFETY:
// 1. Interrupts will be handled once IRQs are enabled.
//    This accesses CPU-local variables and may access the MMIO of the interrupt controllers.
//    No live guards rely on IRQs being disabled (see the safety conditions of
//    `BootstrapCtx::new_once`).
// 2. No later steps disable local IRQs (except temporarily).
unsafe impl BootstrapStep for EnableLocalIrq {
    type Output = ();

    const NAME: &'static str = "irq::EnableLocalIrq";
    const REQUIRED_CONDS: &'static [Condition] = &[
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        TRAP_HANDLING_READY,
        IRQ_CHIP_READY,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];

    unsafe fn run_once(self) {
        crate::arch::irq::enable_local();
    }
}
