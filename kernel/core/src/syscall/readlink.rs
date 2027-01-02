// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::{
        file::file_table::RawFileDesc,
        vfs::{
            inode::SymbolicLink,
            path::{AT_FDCWD, EmptyPathStr, FsPath},
        },
    },
    prelude::*,
    syscall::constants::MAX_FILENAME_LEN,
};

pub(super) fn sys_readlinkat(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    usr_buf_addr: Vaddr,
    usr_buf_len: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    // The Linux ABI declares `bufsiz` as a signed `int`, so the raw argument is
    // truncated to 32 bits and then interpreted as signed, matching Linux's
    // `if (bufsiz <= 0) return -EINVAL;`. This rejects negative lengths, which
    // reach this function as huge `usize` values.
    let usr_buf_len = usr_buf_len as u32 as i32;
    if usr_buf_len <= 0 {
        return Err(errno!(EINVAL, "the buffer length is non-positive"));
    }
    let usr_buf_len = usr_buf_len as usize;

    let user_space = ctx.user_space();
    let path_name = user_space.read_cstring(path_addr, MAX_FILENAME_LEN)?;
    debug!(
        "dirfd = {}, path = {:?}, usr_buf_addr = 0x{:x}, usr_buf_len = 0x{:x}",
        dirfd, path_name, usr_buf_addr, usr_buf_len
    );

    let link_path = {
        let fs_ref = ctx.thread_local.borrow_fs();
        let path_resolver = fs_ref.resolver().read();

        let path_name = path_name.to_string_lossy();
        let fs_path = FsPath::from_fd_at(dirfd, &path_name, EmptyPathStr::Allow)?;
        let path = path_resolver.lookup_no_follow(&fs_path)?;

        match path.inode().read_link()? {
            SymbolicLink::Plain(s) => s,
            SymbolicLink::Path(path) => path_resolver.make_abs_path(&path).into_string(),
        }
    };

    let bytes = link_path.as_bytes();
    let write_len = bytes.len().min(usr_buf_len);
    user_space.write_bytes(usr_buf_addr, &bytes[..write_len])?;
    Ok(SyscallReturn::Return(write_len as _))
}

pub(super) fn sys_readlink(
    path_addr: Vaddr,
    usr_buf_addr: Vaddr,
    usr_buf_len: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    sys_readlinkat(AT_FDCWD, path_addr, usr_buf_addr, usr_buf_len, ctx)
}
