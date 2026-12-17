// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::{
    SyscallReturn,
    sched_getattr::LinuxSchedAttr,
    sched_setattr::{check_sched_policy_permission, update_sched_attr_with},
};
use crate::{prelude::*, thread::Tid};

pub(super) fn sys_sched_setscheduler(
    tid: Tid,
    policy: i32,
    addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if addr == 0 {
        return Err(errno!(EINVAL, "invalid user space address"));
    }

    let prio = ctx.user_space().read_val(addr)?;

    let attr = LinuxSchedAttr {
        sched_policy: policy as u32,
        sched_priority: prio,
        ..Default::default()
    };

    let policy = attr.try_into()?;
    check_sched_policy_permission(policy, ctx)?;
    update_sched_attr_with(tid, ctx, |attr| {
        attr.set_policy(policy);
        Ok(())
    })?;

    Ok(SyscallReturn::Return(0))
}
