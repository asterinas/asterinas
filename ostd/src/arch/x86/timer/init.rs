// SPDX-License-Identifier: MPL-2.0

//! Initialization of the timer.

use super::{TIMER_IRQ, apic, timer_callback};
use crate::{
    arch::kernel::{apic::APIC_READY, tsc::TSC_FREQ_READY},
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    irq::{IRQ_CHIP_READY, LOCAL_IRQ_ENABLED, TRAP_HANDLING_READY},
    mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
    timer::{LOCAL_TIMER_STARTED, TIMER_READY},
};

/// A step that initializes the timer state and enable timer interrupts on BSP.
pub(in crate::arch) struct InitTimerOnBsp;

// SAFETY: `run_once` may calibrate the APIC timer with interrupts from the PIT,
// in which case it temporarily enables IRQs and leaves them disabled.
// The timer is never stopped after it is started.
unsafe impl BootstrapStep for InitTimerOnBsp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnBsp";
    const REQUIRED_CONDS: &'static [Condition] = &[
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        TRAP_HANDLING_READY,
        IRQ_CHIP_READY,
        APIC_READY,
        TSC_FREQ_READY,
    ];
    const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[TIMER_READY, LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        // TODO: Currently, we only enable per-CPU APIC timers. We may also need to enable a global
        // timer, such as a PIT or HPET.

        let mut timer_irq = apic::init_on_bsp();

        timer_irq.on_active(timer_callback);

        TIMER_IRQ.call_once(|| timer_irq);
    }
}

/// A step that enables timer interrupt on this AP.
pub(in crate::arch) struct InitTimerOnAp;

// SAFETY: `run_once` creates the APIC instance of this AP and programs its timer,
// which causes virtualization exceptions in a TDX guest.
// The timer is never stopped after it is started.
unsafe impl BootstrapStep for InitTimerOnAp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnAp";
    const REQUIRED_CONDS: &'static [Condition] = &[
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        TRAP_HANDLING_READY,
        APIC_READY,
        TIMER_READY,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        apic::init_on_ap(TIMER_IRQ.get().unwrap());
    }
}
