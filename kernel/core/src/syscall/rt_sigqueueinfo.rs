// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        self, Pid, pid_table,
        posix_thread::AsPosixThread,
        signal::{c_types::siginfo_t, constants, sig_num::SigNum, signals::raw::RawSignal},
    },
};

/// Queues a signal with caller-supplied information to a process.
///
/// See <https://man7.org/linux/man-pages/man2/rt_sigqueueinfo.2.html>.
pub(super) fn sys_rt_sigqueueinfo(
    pid: Pid,
    sig_num: i32,
    info_ptr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let siginfo = siginfo_t::read_from_user(info_ptr, sig_num, &ctx.user_space())?;

    // A matching TID waives the `si_code` restriction, but delivery is process-directed.
    if pid == ctx.posix_thread.tid() {
        if parse_sig_num(sig_num)?.is_some() {
            ctx.process
                .enqueue_signal(Box::new(RawSignal::new(siginfo)));
        }
        return Ok(SyscallReturn::Return(0));
    }

    if siginfo.si_code >= 0 || siginfo.si_code == constants::SI_TKILL {
        return Err(errno!(
            EPERM,
            "the siginfo uses a code reserved for the kernel"
        ));
    }

    // Resolve the target thread first so `ESRCH` takes precedence over `EINVAL`.
    let target_thread = pid_table::pid_table_mut()
        .get_thread(pid)
        .ok_or_else(|| errno!(ESRCH, "the target process does not exist"))?;
    let target_posix_thread = target_thread.as_posix_thread().unwrap();
    let target_process = target_posix_thread
        .weak_process()
        .upgrade()
        .ok_or_else(|| errno!(ESRCH, "the target process does not exist"))?;

    let sig_num = parse_sig_num(sig_num)?;
    process::check_signal_perm(target_posix_thread, ctx, sig_num)?;

    if sig_num.is_some() {
        target_process.enqueue_signal(Box::new(RawSignal::new(siginfo)));
    }

    Ok(SyscallReturn::Return(0))
}

fn parse_sig_num(sig_num: i32) -> Result<Option<SigNum>> {
    if sig_num == 0 {
        return Ok(None);
    }

    let sig_num =
        u8::try_from(sig_num).map_err(|_| errno!(EINVAL, "the signal number is out of range"))?;
    SigNum::try_from(sig_num).map(Some)
}
