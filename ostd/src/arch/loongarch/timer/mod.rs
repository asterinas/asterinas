// SPDX-License-Identifier: MPL-2.0

//! The timer support.

use spin::Once;

use crate::{
    arch::{
        irq::{HwIrqLine, InterruptSource},
        trap::TrapFrame,
    },
    cpu::PrivilegeLevel,
    irq::{self, IrqLine},
    timer::{self},
};

mod init;

pub(in crate::arch) use self::init::{InitTimerOnAp, InitTimerOnBsp};

static TIMER_IRQ: Once<IrqLine> = Once::new();

pub(super) fn handle_irq(trap_frame: &TrapFrame, privilege_level: PrivilegeLevel) {
    irq::call_irq_callback_functions(
        trap_frame,
        &HwIrqLine::new(TIMER_IRQ.get().unwrap().num(), InterruptSource::Timer),
        privilege_level,
    );
}

fn timer_callback(trapframe: &TrapFrame) {
    timer::call_timer_callback_functions(trapframe);
}
