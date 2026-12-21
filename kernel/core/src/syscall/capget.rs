// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        credentials::c_types::{CUserCapData, CUserCapHeader, LINUX_CAPABILITY_VERSION_3},
        pid_table,
        posix_thread::AsPosixThread,
    },
};

pub(super) fn sys_capget(
    cap_user_header_addr: Vaddr,
    cap_user_data_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let user_space = ctx.user_space();
    let cap_user_header = user_space.read_val::<CUserCapHeader>(cap_user_header_addr)?;

    // Linux accepts all three versions: version 1 has 32-bit capability sets
    // (one data word), while versions 2 and 3 have 64-bit sets (two words).
    const LINUX_CAPABILITY_VERSION_1: u32 = 0x1998_0330;
    const LINUX_CAPABILITY_VERSION_2: u32 = 0x2007_1026;

    let num_data_words = match cap_user_header.version {
        LINUX_CAPABILITY_VERSION_1 => 1,
        LINUX_CAPABILITY_VERSION_2 | LINUX_CAPABILITY_VERSION_3 => 2,
        _ => {
            // Write the supported version back to userspace.
            user_space.write_val(cap_user_header_addr, &LINUX_CAPABILITY_VERSION_3)?;
            // If the data pointer is null, return success per Linux behavior.
            if cap_user_data_addr == 0 {
                return Ok(SyscallReturn::Return(0));
            }
            return Err(errno!(EINVAL, "unsupported capability version"));
        }
    };

    if cap_user_data_addr == 0 {
        return Ok(SyscallReturn::Return(0));
    }

    if cap_user_header.pid.cast_signed() < 0 {
        return Err(errno!(EINVAL, "negative PIDs are not valid"));
    }

    let credentials = if cap_user_header.pid != 0 {
        pid_table::pid_table_mut()
            .get_thread(cap_user_header.pid)
            .ok_or_else(|| errno!(ESRCH, "the target thread does not exist"))?
            .as_posix_thread()
            .unwrap()
            .credentials()
    } else {
        ctx.posix_thread.credentials()
    };

    let permitted_capset = credentials.permitted_capset();
    let effective_capset = credentials.effective_capset();
    let inheritable_capset = credentials.inheritable_capset();

    // 64-bit capabilities are exposed as two sets of 32-bit fields,
    // so we need to split the capability values up.
    let caps_lo = CUserCapData {
        effective: effective_capset.to_lo_hi().0,
        permitted: permitted_capset.to_lo_hi().0,
        inheritable: inheritable_capset.to_lo_hi().0,
    };
    let caps_hi = CUserCapData {
        effective: effective_capset.to_lo_hi().1,
        permitted: permitted_capset.to_lo_hi().1,
        inheritable: inheritable_capset.to_lo_hi().1,
    };

    user_space.write_val(cap_user_data_addr, &caps_lo)?;
    if num_data_words == 2 {
        user_space.write_val(cap_user_data_addr + size_of::<CUserCapData>(), &caps_hi)?;
    }

    Ok(SyscallReturn::Return(0))
}
