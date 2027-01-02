// SPDX-License-Identifier: MPL-2.0

//! Initialization of the interrupt controller.

use loongArch64::register::ecfg::LineBasedInterrupt;

use crate::{
    arch::{irq, irq::chip::eiointc::Eiointc},
    bootstrap::{BootstrapStep, Condition},
    irq::{IRQ_CHIP_READY, LOCAL_IRQ_ENABLED},
};

/// A step that initializes the extended I/O interrupt controller.
pub(in crate::arch) struct InitIrqChip;

// SAFETY: `run_once` programs the registers of the interrupt controller.
// It also overwrites the interrupt mask of the CPU (`ECFG.LIE`).
// So steps that unmask other interrupts must require `IRQ_CHIP_READY`.
unsafe impl BootstrapStep for InitIrqChip {
    type Output = ();

    const NAME: &'static str = "arch::irq::chip::InitIrqChip";
    const REQUIRED_CONDS: &'static [Condition] = &[];
    const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[IRQ_CHIP_READY];

    unsafe fn run_once(self) {
        // FIXME: Support SMP in LoongArch
        Eiointc::init(1);
        for i in irq::IRQ_NUM_MIN..=irq::IRQ_NUM_MAX {
            Eiointc::enable(i);
        }
        loongArch64::register::ecfg::set_lie(
            LineBasedInterrupt::HWI0
                | LineBasedInterrupt::HWI1
                | LineBasedInterrupt::HWI2
                | LineBasedInterrupt::HWI3
                | LineBasedInterrupt::HWI4
                | LineBasedInterrupt::HWI5
                | LineBasedInterrupt::HWI6
                | LineBasedInterrupt::HWI7,
        );
    }
}
