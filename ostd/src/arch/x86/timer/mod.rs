// SPDX-License-Identifier: MPL-2.0

//! The timer support.

// Set this module's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "timer: "
    };
}

mod apic;
mod hpet;
mod init;
pub(in crate::arch) mod pit;

use spin::Once;

pub(in crate::arch) use self::init::{InitTimerOnAp, InitTimerOnBsp};
use super::trap::TrapFrame;
use crate::irq::IrqLine;

static TIMER_IRQ: Once<IrqLine> = Once::new();

fn timer_callback(trapframe: &TrapFrame) {
    crate::timer::call_timer_callback_functions(trapframe);

    apic::timer_callback();
}
