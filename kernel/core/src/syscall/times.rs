// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{prelude::*, time::clocks::MonotonicClock};

/// `struct tms` in Linux.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct CTms {
    tms_utime: i64,
    tms_stime: i64,
    tms_cutime: i64,
    tms_cstime: i64,
}

/// Linux reports these values in clock ticks of `USER_HZ` per second.
const CLK_TCK: u128 = 100;

fn to_ticks(duration: Duration) -> i64 {
    (duration.as_nanos() * CLK_TCK / 1_000_000_000) as i64
}

pub(super) fn sys_times(buf_addr: Vaddr, ctx: &Context) -> Result<SyscallReturn> {
    let prof_clock = ctx.process.prof_clock();
    let (children_user, children_kernel) = ctx.process.reaped_children_stats().lock().get();

    let times = CTms {
        tms_utime: to_ticks(prof_clock.user_clock().read_time()),
        tms_stime: to_ticks(prof_clock.kernel_clock().read_time()),
        tms_cutime: to_ticks(children_user),
        tms_cstime: to_ticks(children_kernel),
    };

    // `buf` is allowed to be NULL.
    if buf_addr != 0 {
        ctx.user_space().write_val(buf_addr, &times)?;
    }

    // The return value is the elapsed real time in ticks since an arbitrary
    // point in the past (boot), which callers use to measure elapsed time.
    Ok(SyscallReturn::Return(
        to_ticks(MonotonicClock::get().read_time()) as _,
    ))
}
