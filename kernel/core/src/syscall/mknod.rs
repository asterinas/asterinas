// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::{
        self,
        file::{InodeMode, InodeType, file_table::RawFileDesc},
        vfs::{
            inode::MknodType,
            path::{AT_FDCWD, EmptyPathStr, FsPath},
        },
    },
    prelude::*,
    syscall::constants::MAX_FILENAME_LEN,
};

pub(super) fn sys_mknodat(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    mode: u16,
    dev: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let path_name = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    let fs_ref = ctx.thread_local.borrow_fs();
    let inode_mode = InodeMode::from_bits_truncate(mode);
    let inode_type = InodeType::from_raw_mode(mode)?;
    debug!(
        "dirfd = {}, path = {:?}, inode_mode = {:?}, inode_type = {:?}, dev = {}",
        dirfd, path_name, inode_mode, inode_type, dev
    );

    let (dir_path, name) = {
        let path_name = path_name.to_string_lossy();
        let fs_path = FsPath::from_fd_at(dirfd, &path_name, EmptyPathStr::Reject)?;
        fs_ref
            .resolver()
            .read()
            .lookup_unresolved_no_follow(&fs_path)?
            .into_parent_and_filename()?
    };
    let inode_mode = InodeMode::from_bits_truncate(
        dir_path.strip_sgid_for_new_child(inode_mode)?.bits() & !fs_ref.umask().get(),
    );

    match inode_type {
        InodeType::File => {
            let _ = dir_path.new_child(&name, InodeType::File, inode_mode)?;
        }
        InodeType::CharDevice => {
            let _ = dir_path.mknod(&name, inode_mode, MknodType::CharDevice(dev as u64))?;
        }
        InodeType::BlockDevice => {
            let _ = dir_path.mknod(&name, inode_mode, MknodType::BlockDevice(dev as u64))?;
        }
        InodeType::NamedPipe => {
            let _ = dir_path.mknod(&name, inode_mode, MknodType::NamedPipe)?;
        }
        InodeType::Socket => {
            let _ = dir_path.new_child(&name, InodeType::Socket, inode_mode)?;
        }
        _ => return Err(errno!(EPERM, "unimplemented file types")),
    }
    fs::vfs::notify::on_create(&dir_path, || name);
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_mknod(
    path_addr: Vaddr,
    mode: u16,
    dev: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    sys_mknodat(AT_FDCWD, path_addr, mode, dev, ctx)
}
