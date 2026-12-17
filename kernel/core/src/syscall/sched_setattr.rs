// SPDX-License-Identifier: MPL-2.0

use super::{SyscallReturn, sched_getattr::read_linux_sched_attr_from_user};
use crate::{
    prelude::*,
    process::{
        ResourceType, UserNamespace, credentials::capabilities::CapSet, pid_table,
        posix_thread::AsPosixThread,
    },
    sched::{SchedAttr, SchedPolicy},
    security::lsm::hooks as lsm_hooks,
    thread::Tid,
};

pub(super) fn sys_sched_setattr(
    tid: Tid,
    addr: Vaddr,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if addr == 0 {
        return Err(errno!(EINVAL, "invalid user space address"));
    }
    if flags != 0 {
        // Linux also has no support for any flags yet.
        return Err(errno!(EINVAL, "invalid flags"));
    }

    let attr = read_linux_sched_attr_from_user(addr, ctx)?;
    let policy = SchedPolicy::try_from(attr)?;
    check_sched_policy_permission(policy, ctx)?;
    update_sched_attr_with(tid, ctx, |attr| {
        attr.set_policy(policy);
        Ok(())
    })?;

    Ok(SyscallReturn::Return(0))
}

/// Checks whether the caller may use `policy`.
///
/// A real-time policy requires `CAP_SYS_NICE`, unless the caller's
/// `RLIMIT_RTPRIO` covers the requested priority.
pub(super) fn check_sched_policy_permission(policy: SchedPolicy, ctx: &Context) -> Result<()> {
    let SchedPolicy::RealTime { rt_prio, .. } = policy else {
        return Ok(());
    };

    if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        UserNamespace::get_init_singleton().as_ref(),
        ctx.posix_thread,
        CapSet::SYS_NICE,
    ))
    .is_ok()
    {
        return Ok(());
    }

    let rtprio_limit = ctx
        .process
        .resource_limits()
        .get_rlimit(ResourceType::RLIMIT_RTPRIO)
        .get_cur();
    if u64::from(rt_prio.get()) <= rtprio_limit {
        return Ok(());
    }

    Err(errno!(
        EPERM,
        "a real-time policy requires CAP_SYS_NICE or a sufficient RLIMIT_RTPRIO"
    ))
}

pub(super) fn update_sched_attr_with<T>(
    tid: Tid,
    ctx: &Context,
    f: impl FnOnce(&SchedAttr) -> Result<T>,
) -> Result<T> {
    if tid.cast_signed() < 0 {
        return Err(errno!(EINVAL, "all negative TIDs are not valid"));
    }

    if tid == 0 {
        return f(ctx.thread.sched_attr());
    }

    let Some(thread) = pid_table::pid_table_mut().get_thread(tid) else {
        return Err(errno!(ESRCH, "the target thread does not exist"));
    };

    let target = thread.as_posix_thread().unwrap();
    let target_creds = target.credentials();
    let caller_uid = ctx.posix_thread.credentials().euid();
    if caller_uid != target_creds.ruid() && caller_uid != target_creds.euid() {
        lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            UserNamespace::get_init_singleton().as_ref(),
            ctx.posix_thread,
            CapSet::SYS_NICE,
        ))?;
    }

    f(thread.sched_attr())
}
