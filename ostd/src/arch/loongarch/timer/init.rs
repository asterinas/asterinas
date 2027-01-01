// SPDX-License-Identifier: MPL-2.0

//! Initialization of the timer.

use loongArch64::register::{
    ecfg::{self, LineBasedInterrupt},
    tcfg, ticlr,
};

use super::{TIMER_IRQ, timer_callback};
use crate::{
    arch::{self},
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    irq::{IRQ_CHIP_READY, IrqLine, LOCAL_IRQ_ENABLED},
    mm::heap::HEAP_READY,
    timer::{self, LOCAL_TIMER_STARTED, TIMER_READY},
};

/// A step that initializes the timer on the BSP.
pub(in crate::arch) struct InitTimerOnBsp;

// SAFETY:
// 1. `run_once` allocates an IRQ line, which needs the heap.
//    It starts the timer, so IRQs must be disabled.
//    It unmasks the timer interrupt,
//    which must be done after `InitIrqChip` overwrites the interrupt mask.
// 2. The timer is never stopped after it is started.
unsafe impl BootstrapStep for InitTimerOnBsp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnBsp";
    const REQUIRED_CONDS: &'static [Condition] = &[
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        IRQ_CHIP_READY,
        HEAP_READY,
    ];
    const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[TIMER_READY, LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        TIMER_IRQ.call_once(|| {
            let mut timer_irq = IrqLine::alloc().unwrap();
            timer_irq.on_active(timer_callback);
            timer_irq
        });

        // `TCFG`'s initial countdown value is expressed in multiples of four counter cycles.
        // Reference: <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html#timer-configuration>
        const TIMER_GRANULARITY_CYCLES: usize = 4;
        let interval_cycles =
            ((arch::tsc_freq() / timer::TIMER_FREQ) as usize) & !(TIMER_GRANULARITY_CYCLES - 1);
        assert!(
            interval_cycles > 0,
            "TSC frequency is too low for the timer frequency"
        );

        // TODO: `TCFG`, `TICLR` and `ECFG.LIE` are per-hart. Program them on each AP
        // once `arch::init_on_ap` is implemented, mirroring the RISC-V port's
        // `timer::InitTimerOnAp`. Today only the BSP reaches this code.
        tcfg::set_en(false);
        ticlr::clear_timer_interrupt();
        tcfg::set_init_val(interval_cycles);
        tcfg::set_periodic(true);
        tcfg::set_en(true);

        ecfg::set_lie(ecfg::read().lie() | LineBasedInterrupt::TIMER);
    }
}

/// A step that initializes the timer on this AP.
///
/// This is not implemented yet because SMP is not supported.
pub(in crate::arch) struct InitTimerOnAp;

// SAFETY: `run_once` never returns.
unsafe impl BootstrapStep for InitTimerOnAp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnAp";
    const REQUIRED_CONDS: &'static [Condition] = &[TIMER_READY];
    const WILL_ADD_CONDS: &'static [Condition] = &[LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        unimplemented!()
    }
}
