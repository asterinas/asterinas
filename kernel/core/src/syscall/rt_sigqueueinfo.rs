// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        self, Pid, pid_table,
        posix_thread::AsPosixThread,
        signal::{
            c_types::{SigInfoLayout, siginfo_t},
            constants,
            sig_num::SigNum,
            signals::raw::RawSignal,
        },
    },
};

// Size of 64-bit `kernel_siginfo_t`; bytes beyond this are extension padding.
const KERNEL_SIGINFO_SIZE: usize = 48;

/// Queues a signal with caller-supplied information to a process.
///
/// See <https://man7.org/linux/man-pages/man2/rt_sigqueueinfo.2.html>.
pub(super) fn sys_rt_sigqueueinfo(
    pid: Pid,
    sig_num: i32,
    info_ptr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let siginfo = {
        const { assert!(KERNEL_SIGINFO_SIZE <= size_of::<siginfo_t>()) };
        let user_space = ctx.user_space();
        let mut info = siginfo_t::new_zeroed();
        user_space.read_bytes(info_ptr, &mut info.as_mut_bytes()[..KERNEL_SIGINFO_SIZE])?;
        info.si_signo = sig_num;

        if matches!(
            info.layout(),
            SigInfoLayout::UnknownKill | SigInfoLayout::UnknownRt | SigInfoLayout::UnknownOther
        ) {
            let extension_ptr = info_ptr
                .checked_add(KERNEL_SIGINFO_SIZE)
                .ok_or_else(|| errno!(EFAULT, "the siginfo address overflows"))?;
            let extension = &mut info.as_mut_bytes()[KERNEL_SIGINFO_SIZE..];
            user_space.read_bytes(extension_ptr, extension)?;
            if extension.iter().any(|&byte| byte != 0) {
                return Err(errno!(
                    E2BIG,
                    "the siginfo contains non-zero extension bytes for an unknown layout"
                ));
            }
        }
        info
    };

    // A matching TID waives the `si_code` restriction for process-directed delivery.
    if (siginfo.si_code >= 0 || siginfo.si_code == constants::SI_TKILL)
        && pid != ctx.posix_thread.tid()
    {
        return Err(errno!(
            EPERM,
            "the siginfo uses a code reserved for the kernel"
        ));
    }

    // Resolve the target thread first so `ESRCH` takes precedence over `EINVAL`.
    let target_thread;
    let target_posix_thread = if pid == ctx.posix_thread.tid() {
        ctx.posix_thread
    } else {
        target_thread = pid_table::pid_table_mut()
            .get_thread(pid)
            .ok_or_else(|| errno!(ESRCH, "the target process does not exist"))?;
        target_thread.as_posix_thread().unwrap()
    };

    let target_process = target_posix_thread
        .weak_process()
        .upgrade()
        .ok_or_else(|| errno!(ESRCH, "the target process does not exist"))?;

    let sig_num = if sig_num == 0 {
        None
    } else {
        let sig_num = u8::try_from(sig_num)
            .map_err(|_| errno!(EINVAL, "the signal number is out of range"))?;
        Some(SigNum::try_from(sig_num)?)
    };

    process::check_signal_perm(target_posix_thread, ctx, sig_num)?;

    if sig_num.is_some() {
        target_process.enqueue_signal(Box::new(RawSignal::new(siginfo)));
    }

    Ok(SyscallReturn::Return(0))
}
