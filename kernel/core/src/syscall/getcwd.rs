// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::{utils::PATH_MAX, vfs::path::AbsPathResult},
    prelude::*,
};

pub(super) fn sys_getcwd(buf: Vaddr, len: usize, ctx: &Context) -> Result<SyscallReturn> {
    let abs_path = {
        let fs_ref = ctx.thread_local.borrow_fs();
        let path_resolver = fs_ref.resolver().read();
        path_resolver.make_abs_path(path_resolver.cwd())?
    };

    debug!("getcwd: {:?}", abs_path);

    // Linux will add a "(unreachable)" prefix to the path if the CWD is not reachable.
    // However, according to POSIX, `getcwd()` should fail with ENOENT in this case.
    // `glibc` treats the Linux's behavior as a bug and handles the Linux-specific prefix
    // to conform to POSIX. Here follows Linux's behavior to keep compatibility.
    //
    // Reference: <https://man7.org/linux/man-pages/man3/getcwd.3.html>
    let abs_path = match abs_path {
        AbsPathResult::Reachable(s) => s,
        AbsPathResult::Unreachable(s) => alloc::format!("(unreachable){}", s),
    };

    // Check the final path length again because adding the "(unreachable)"
    // prefix may push it over the limit.
    if abs_path.len() >= PATH_MAX {
        return Err(errno!(ENAMETOOLONG, "the CWD path is too long"));
    }

    let cwd = CString::new(abs_path)?;
    let bytes = cwd.as_bytes_with_nul();
    if bytes.len() > len {
        return Err(errno!(ERANGE, "the CWD buffer is too small"));
    }
    ctx.user_space().write_bytes(buf, bytes)?;

    Ok(SyscallReturn::Return(bytes.len() as _))
}
