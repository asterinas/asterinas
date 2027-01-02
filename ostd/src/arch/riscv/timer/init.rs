// SPDX-License-Identifier: MPL-2.0

//! Initialization of the timer.

use core::sync::atomic::Ordering;

use super::{
    SET_NEXT_TIMER_FN, TIMEBASE_FREQ, TIMER_INTERVAL, TIMER_IRQ, is_sstc_enabled, set_next_timer,
    set_next_timer_sstc, timer_callback,
};
use crate::{
    arch::boot::DEVICE_TREE,
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    irq::{IrqLine, LOCAL_IRQ_ENABLED, TRAP_HANDLING_READY},
    mm::heap::HEAP_READY,
    smp::APS_BOOTED,
    timer::{LOCAL_TIMER_STARTED, TIMER_FREQ, TIMER_READY},
};

/// A step that initializes the timer module on the BSP.
pub(in crate::arch) struct InitTimerOnBsp;

// SAFETY:
// 1. `run_once` reads the frequency from the device tree
//    and checks the detected CPU features.
//    It mutates a static variable, so APs must not have been booted.
//    It allocates an IRQ line, which needs the heap.
//    It unmasks timer interrupts, so the trap handler must be ready.
// 2. The timer is never stopped after it is started.
unsafe impl BootstrapStep for InitTimerOnBsp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnBsp";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        TRAP_HANDLING_READY,
    ];
    const CONFLICTING_CONDS: &'static [Condition] = &[APS_BOOTED, LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[TIMER_READY, LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        TIMEBASE_FREQ.store(
            DEVICE_TREE
                .get()
                .unwrap()
                .cpus()
                .next()
                .unwrap()
                .timebase_frequency() as u64,
            Ordering::Relaxed,
        );
        TIMER_INTERVAL.store(
            TIMEBASE_FREQ.load(Ordering::Relaxed) / TIMER_FREQ,
            Ordering::Relaxed,
        );
        if is_sstc_enabled() {
            // SAFETY: Mutating the static variable `SET_NEXT_TIMER_FN` is safe here
            // because this step runs only once on the bootstrapping hart, before
            // application harts are booted and before the timer is started.
            unsafe {
                SET_NEXT_TIMER_FN = set_next_timer_sstc;
            }
        }

        TIMER_IRQ.call_once(|| {
            let mut timer_irq = IrqLine::alloc().unwrap();
            timer_irq.on_active(timer_callback);

            timer_irq
        });

        // SAFETY: This step runs only once on the bootstrapping hart.
        // `TRAP_HANDLING_READY` is required and the static variables are set above.
        unsafe { init_current_hart() };
    }
}

/// A step that initializes the timer on this AP.
pub(in crate::arch) struct InitTimerOnAp;

// SAFETY: `run_once` programs the timer of this AP according to the state set by the BSP.
// It unmasks timer interrupts, so the trap handler must be ready.
// The timer is never stopped after it is started.
unsafe impl BootstrapStep for InitTimerOnAp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnAp";
    const REQUIRED_CONDS: &'static [Condition] = &[TRAP_HANDLING_READY, TIMER_READY];
    const WILL_ADD_CONDS: &'static [Condition] = &[LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        // SAFETY: This step runs only once on the current application hart.
        // `TRAP_HANDLING_READY` and `TIMER_READY` are required.
        unsafe { init_current_hart() };
    }
}

/// Initializes the timer on the current hart.
///
/// # Safety
///
/// The caller must ensure that
/// 1. this function has not been called on the current hart;
/// 2. the trap handler of the current hart is ready; and
/// 3. [`TIMER_IRQ`], [`TIMER_INTERVAL`], and [`SET_NEXT_TIMER_FN`] are initialized.
unsafe fn init_current_hart() {
    set_next_timer();
    // SAFETY: Accessing the `sie` CSR to enable the timer interrupt is safe
    // here because the caller ensures that the trap handler and `TIMER_IRQ` are
    // ready, and we ensure that only the timer interrupt bit is set without
    // affecting other interrupt sources.
    unsafe {
        riscv::register::sie::set_stimer();
    }
}
