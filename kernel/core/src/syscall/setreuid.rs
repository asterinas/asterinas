// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{Uid, posix_thread::ContextPthreadAdminApi},
};

pub(super) fn sys_setreuid(ruid: i32, euid: i32, ctx: &Context) -> Result<SyscallReturn> {
    let ruid = if ruid >= 0 {
        Some(Uid::new(ruid.cast_unsigned()))
    } else {
        None
    };

    let euid = if euid >= 0 {
        Some(Uid::new(euid.cast_unsigned()))
    } else {
        None
    };

    debug!("ruid = {:?}, euid = {:?}", ruid, euid);

    let credentials = ctx.credentials_mut();
    credentials.set_reuid(&ctx.process, ruid, euid)?;

    Ok(SyscallReturn::Return(0))
}
