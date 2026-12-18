// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        self, Pid, pid_table,
        signal::{
            c_types::siginfo_t,
            constants,
            sig_num::SigNum,
            signals::{Signal, raw::RawSignal},
        },
    },
};

/// Queues a signal to a thread group, with the details supplied by the caller.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.15/source/kernel/signal.c#L4188>.
pub(super) fn sys_rt_sigqueueinfo(
    pid: Pid,
    sig_num: i32,
    info_ptr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let mut siginfo: siginfo_t = ctx.user_space().read_val(info_ptr)?;

    // A matching TID waives the `si_code` restriction for process-directed delivery.
    if (siginfo.si_code >= 0 || siginfo.si_code == constants::SI_TKILL)
        && pid != ctx.posix_thread.tid()
    {
        return Err(errno!(
            EPERM,
            "the siginfo uses a code reserved for the kernel"
        ));
    }

    // Resolve PID or TID first so `ESRCH` takes precedence over `EINVAL`.
    let target_pid = if pid == ctx.process.pid() || pid == ctx.posix_thread.tid() {
        ctx.process.pid()
    } else {
        let pid_entry = pid_table::pid_table_mut().get_entry(pid);
        pid_entry
            .and_then(|entry| entry.process_of_thread())
            .ok_or_else(|| errno!(ESRCH, "the target process does not exist"))?
            .pid()
    };

    let sig_num = if sig_num == 0 {
        None
    } else {
        let sig_num = u8::try_from(sig_num)
            .map_err(|_| errno!(EINVAL, "the signal number is out of range"))?;
        Some(SigNum::try_from(sig_num)?)
    };

    let signal = sig_num.map(|sig_num| {
        siginfo.si_signo = i32::from(sig_num.as_u8());
        Box::new(RawSignal::new(siginfo)) as Box<dyn Signal>
    });

    process::kill(target_pid, signal, ctx)?;
    Ok(SyscallReturn::Return(0))
}
