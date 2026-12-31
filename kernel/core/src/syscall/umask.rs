// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::prelude::*;

pub(super) fn sys_umask(mask: u16, ctx: &Context) -> Result<SyscallReturn> {
    debug!("mask = 0o{:o}", mask);
    // Linux truncates the requested mask to the permission bits instead of
    // rejecting high bits: mask & S_IRWXUGO in kernel/sys.c.
    let mask = mask & 0o777;
    let old_mask = ctx.thread_local.borrow_fs().swap_umask(mask.try_into()?);
    Ok(SyscallReturn::Return(old_mask.get() as _))
}
