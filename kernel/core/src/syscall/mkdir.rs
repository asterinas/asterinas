// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs,
    fs::{
        file::{InodeMode, InodeType, file_table::RawFileDesc},
        vfs::path::{AT_FDCWD, EmptyPathStr, FsPath},
    },
    prelude::*,
    syscall::constants::MAX_FILENAME_LEN,
};

pub(super) fn sys_mkdirat(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    mode: u16,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    debug!("dirfd = {}, path = {:?}, mode = {}", dirfd, path, mode);

    let fs_ref = ctx.thread_local.borrow_fs();
    let (dir_path, name) = {
        let path = path.to_string_lossy();
        let fs_path = FsPath::from_fd_at(dirfd, &path, EmptyPathStr::Reject)?;
        fs_ref
            .resolver()
            .read()
            .lookup_unresolved_no_follow(&fs_path)?
            .into_parent_and_basename()?
    };

    // A new directory inherits the group and the set-group-ID bit from a
    // set-group-ID parent, as Linux's `inode_init_owner()` does.
    let parent_mode = dir_path.mode()?;
    let inherit_setgid = parent_mode.contains(InodeMode::S_ISGID);

    let mut inode_mode = InodeMode::from_bits_truncate(mode & !fs_ref.umask().get());
    if inherit_setgid {
        inode_mode |= InodeMode::S_ISGID;
    }

    let new_dir = dir_path.new_child(&name, InodeType::Dir, inode_mode)?;
    if inherit_setgid {
        new_dir.set_group(dir_path.group()?)?;
    }
    fs::vfs::notify::on_mkdir(&dir_path, || name);
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_mkdir(path_addr: Vaddr, mode: u16, ctx: &Context) -> Result<SyscallReturn> {
    sys_mkdirat(AT_FDCWD, path_addr, mode, ctx)
}
