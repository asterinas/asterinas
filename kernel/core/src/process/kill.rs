// SPDX-License-Identifier: MPL-2.0

use super::{
    Pgid, Pid, Process, pid_table,
    posix_thread::AsPosixThread,
    signal::{constants::SIGCONT, sig_num::SigNum, signals::Signal},
};
use crate::{
    prelude::*,
    process::{ResourceType, credentials::capabilities::CapSet, posix_thread::PosixThread},
    security::lsm::hooks as lsm_hooks,
    thread::Tid,
};

/// Sends a signal to a process, using the current process as the sender.
///
/// The credentials of the current process will be checked to determine
/// if it is authorized to send the signal to this particular target process.
///
/// If `signal` is `None`, this method will only check permission without sending
/// any signal.
pub(crate) fn kill(pid: Pid, signal: Option<Box<dyn Signal>>, ctx: &Context) -> Result<()> {
    // Fast path: If the signal is sent to self, we can skip most checks.
    if pid == ctx.process.pid() {
        let Some(signal) = signal else {
            return Ok(());
        };

        if !ctx.posix_thread.has_signal_blocked(signal.num()) {
            // Killing the current thread does not raise any permission issues.
            check_sigpending_limit(ctx.posix_thread, signal.as_ref())?;
            ctx.posix_thread.enqueue_signal(signal);
            return Ok(());
        }

        return kill_process(ctx.process.as_ref(), Some(signal), ctx);
    }

    // Slow path
    let process = pid_table::pid_table_mut()
        .get_process(pid)
        .ok_or_else(|| errno!(ESRCH, "the target process does not exist"))?;

    kill_process(&process, signal, ctx)
}

/// Sends a signal to all processes in a group, using the current process
/// as the sender.
///
/// The credentials of the current process will be checked to determine
/// if it is authorized to send the signal to the target group.
///
/// If `signal` is `None`, this method will only check permission without sending
/// any signal.
pub(crate) fn kill_group<S: Signal + Clone>(
    pgid: Pgid,
    signal: Option<S>,
    ctx: &Context,
) -> Result<()> {
    let process_group = pid_table::pid_table_mut()
        .get_process_group(&pgid)
        .ok_or_else(|| errno!(ESRCH, "the target group does not exist"))?;

    let mut result = Ok(());

    let inner = process_group.lock();
    for process in inner.iter() {
        let res = kill_process(
            &process,
            signal.clone().map(|s| Box::new(s) as Box<dyn Signal>),
            ctx,
        );
        if res.is_err_and(|err| err.error() != Errno::EPERM) {
            result = res;
        }
    }

    result
}

/// Sends a signal to a target thread, using the current process
/// as the sender.
///
/// Checks the target thread belongs to the target process if `tgid` is provided.
///
/// If `signal` is `None`, this method will only check permission without sending
/// any signal.
pub(crate) fn tgkill(
    tid: Tid,
    tgid: Option<Pid>,
    signal: Option<Box<dyn Signal>>,
    ctx: &Context,
) -> Result<()> {
    let thread = pid_table::pid_table_mut()
        .get_thread(tid)
        .ok_or_else(|| errno!(ESRCH, "the target thread does not exist"))?;
    let target_posix_thread = thread.as_posix_thread().unwrap();

    if let Some(tgid) = tgid {
        // Check the TGID
        let pid = target_posix_thread.process().pid();
        if pid != tgid {
            return Err(errno!(
                ESRCH,
                "the combination of the TGID and the TID is not valid"
            ));
        }
    }

    // Check permission
    let signum = signal.as_ref().map(|signal| signal.num());
    check_signal_perm(target_posix_thread, ctx, signum)?;

    if thread.is_exited() {
        return Ok(());
    }

    if let Some(signal) = signal {
        // We've checked the permission issues above.
        // FIXME: We should take some lock while checking the permission to avoid race conditions.
        check_sigpending_limit(target_posix_thread, signal.as_ref())?;
        target_posix_thread.enqueue_signal(signal);
    }

    Ok(())
}

/// Sends a signal to all processes except current process and init process, using
/// the current process as the sender.
///
/// The credentials of the current process will be checked to determine
/// if it is authorized to send the signal to the target group.
pub(crate) fn kill_all<S: Signal + Clone>(signal: Option<S>, ctx: &Context) -> Result<()> {
    let mut result = Ok(());

    for process in pid_table::pid_table_mut().iter_processes() {
        if Arc::ptr_eq(&ctx.process, &process) || process.is_init_process() {
            continue;
        }

        let res = kill_process(
            &process,
            signal.clone().map(|s| Box::new(s) as Box<dyn Signal>),
            ctx,
        );
        if res.is_err_and(|err| err.error() != Errno::EPERM) {
            result = res;
        }
    }

    result
}

fn kill_process(process: &Process, signal: Option<Box<dyn Signal>>, ctx: &Context) -> Result<()> {
    let signum = signal.as_ref().map(|signal| signal.num());
    let target_main_thread = process.main_thread();
    check_signal_perm(target_main_thread.as_posix_thread().unwrap(), ctx, signum)?;

    if let Some(signal) = signal {
        check_sigpending_limit(
            target_main_thread.as_posix_thread().unwrap(),
            signal.as_ref(),
        )?;
        process.enqueue_signal(signal);
    }

    Ok(())
}

/// Checks that queueing `signal` for `target` stays within `RLIMIT_SIGPENDING`.
///
/// Only queued signals (real-time signals) are accounted. Like Linux, the
/// limit applies to the total number of queued signals of all processes and
/// threads that share the target's real user ID in the same user namespace,
/// and the sender gets `EAGAIN` once the total reaches the limit.
fn check_sigpending_limit(target: &PosixThread, signal: &dyn Signal) -> Result<()> {
    if signal.num().is_std() {
        return Ok(());
    }

    let process = target.process();
    let limit = process
        .resource_limits()
        .get_rlimit(ResourceType::RLIMIT_SIGPENDING)
        .get_cur();
    let target_ruid = target.credentials().ruid();
    let target_user_ns = process.user_ns().lock().clone();

    // Take a snapshot of the live processes and threads so that the PID table
    // lock is not held while inspecting their signal queues.
    let (processes, threads) = {
        let pid_table = pid_table::pid_table_mut();
        (
            pid_table.iter_processes().collect::<Vec<_>>(),
            pid_table.iter_threads().collect::<Vec<_>>(),
        )
    };

    let mut pending = 0usize;
    for other in processes {
        if !Arc::ptr_eq(&other.user_ns().lock(), &target_user_ns) {
            continue;
        }
        let main_thread = other.main_thread();
        let main_posix = main_thread.as_posix_thread().unwrap();
        if main_posix.credentials().ruid() == target_ruid {
            pending += other.sig_queues().count();
        }
    }
    for thread in threads {
        let Some(posix_thread) = thread.as_posix_thread() else {
            continue;
        };
        if !Arc::ptr_eq(&posix_thread.process().user_ns().lock(), &target_user_ns) {
            continue;
        }
        if posix_thread.credentials().ruid() == target_ruid {
            pending += posix_thread.sig_queues().count();
        }
    }

    if pending as u64 >= limit {
        return Err(errno!(
            EAGAIN,
            "the number of pending signals reaches RLIMIT_SIGPENDING"
        ));
    }

    Ok(())
}

// Reference: <https://elixir.bootlin.com/linux/v6.17/source/kernel/signal.c#L799>.
fn check_signal_perm(target: &PosixThread, ctx: &Context, signum: Option<SigNum>) -> Result<()> {
    let target_process = target.process();

    if Arc::ptr_eq(&target_process, &ctx.process) {
        return Ok(());
    }

    let current_cred = ctx.posix_thread.credentials();
    let target_cred = target.credentials();
    if current_cred.euid() == target_cred.suid()
        || current_cred.euid() == target_cred.ruid()
        || current_cred.ruid() == target_cred.suid()
        || current_cred.ruid() == target_cred.ruid()
    {
        return Ok(());
    }

    if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        target_process.user_ns().lock().as_ref(),
        ctx.posix_thread,
        CapSet::KILL,
    ))
    .is_ok()
    {
        return Ok(());
    }

    if let Some(signum) = signum
        && signum == SIGCONT
    {
        let target_sid = target_process.sid();
        let current_sid = ctx.process.sid();
        if target_sid == current_sid {
            return Ok(());
        }
    }

    Err(errno!(
        EPERM,
        "sending signal to the target process or thread is not allowed"
    ))
}
