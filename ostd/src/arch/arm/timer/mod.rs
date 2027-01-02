// SPDX-License-Identifier: MPL-2.0

//! The timer support.

use core::{
    arch::asm,
    sync::atomic::{AtomicUsize, Ordering},
};

use spin::Once;

use crate::{
    arch::{irq::MappedIrqLine, trap::TrapFrame},
    cpu_local_cell,
};

mod init;

pub(in crate::arch) use self::init::{InitTimerOnAp, InitTimerOnBsp};

static TIMER_IRQ: Once<MappedIrqLine> = Once::new();

static COUNTER_STEP: AtomicUsize = AtomicUsize::new(0);
cpu_local_cell! {
    static COUNTER_VAL: usize = 0;
}

fn timer_callback(trapframe: &TrapFrame) {
    crate::timer::call_timer_callback_functions(trapframe);

    set_next_timer();
}

fn set_next_timer() {
    let new_val = {
        let old_val = COUNTER_VAL.load();
        let step = COUNTER_STEP.load(Ordering::Relaxed);
        old_val.wrapping_add(step)
    };

    COUNTER_VAL.store(new_val);

    // SAFETY: It is safe to update the timer compare value.
    unsafe {
        asm!(
            "msr cntv_cval_el0, {new_val}",
            new_val = in(reg) new_val,
        );
    }
}
