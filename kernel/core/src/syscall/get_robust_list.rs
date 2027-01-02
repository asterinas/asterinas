// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        pid_table,
        posix_thread::{AsPosixThread, RobustListHead, alien_access::AlienAccessMode},
    },
    thread::Tid,
};

pub(super) fn sys_get_robust_list(
    tid: Tid,
    head_ptr: Vaddr,
    len_ptr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!(
        "tid = {}, head_ptr = {:#x}, len_ptr = {:#x}",
        tid.cast_signed(),
        head_ptr,
        len_ptr
    );

    let robust_list = if tid == 0 {
        ctx.posix_thread.robust_list()
    } else {
        if tid.cast_signed() < 0 {
            return Err(errno!(ESRCH, "the target thread does not exist"));
        }

        let target_thread = pid_table::pid_table_mut()
            .get_thread(tid)
            .ok_or_else(|| errno!(ESRCH, "the target thread does not exist"))?;
        let target_posix_thread = target_thread
            .as_posix_thread()
            .ok_or_else(|| errno!(ESRCH, "the target thread is not a POSIX thread"))?;

        // Keep a strong reference to the target process so that the LSM alien-access
        // check cannot race with process reaping and see a dropped `Weak<Process>`.
        let target_process = target_posix_thread
            .weak_process()
            .upgrade()
            .ok_or_else(|| errno!(ESRCH, "the target thread does not exist"))?;

        // Hold the target process's VMAR lock across the permission check and the
        // read to serialize with `execve` (which clears the robust list before
        // activating the new VMAR and applying new credentials).
        let _vmar_guard = target_process.lock_vmar();

        target_posix_thread
            .check_alien_access_from(ctx.posix_thread, AlienAccessMode::READ_WITH_REAL_CREDS)?;

        target_posix_thread.robust_list()
    };

    let user_space = ctx.user_space();
    user_space.write_val(len_ptr, &size_of::<RobustListHead>())?;
    user_space.write_val(head_ptr, &robust_list)?;

    Ok(SyscallReturn::Return(0))
}
