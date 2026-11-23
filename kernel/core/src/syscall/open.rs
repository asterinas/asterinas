// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs,
    fs::{
        file::{
            AccessMode, CreationFlags, FileLike, InodeHandle, InodeMode, InodeType, OpenArgs,
            StatusFlags,
            file_table::{FdFlags, FileTableInsert, RawFileDesc},
        },
        vfs::{
            inode::HardLinkability,
            path::{AT_FDCWD, EmptyPathStr, FsPath, LookupResult, PathResolver},
        },
    },
    prelude::*,
    syscall::constants::MAX_FILENAME_LEN,
};

pub(super) fn sys_openat(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    flags: u32,
    mode: u16,
    ctx: &Context,
) -> Result<SyscallReturn> {
    // Linux masks flags for O_PATH before checking them or reading the pathname.
    // See build_open_how() and build_open_flags() in Linux fs/open.c.
    let flags = if StatusFlags::from_bits_truncate(flags).contains(StatusFlags::O_PATH) {
        const O_PATH_FLAGS: u32 = StatusFlags::O_PATH.bits()
            | CreationFlags::O_DIRECTORY.bits()
            | CreationFlags::O_NOFOLLOW.bits()
            | CreationFlags::O_CLOEXEC.bits();
        flags & O_PATH_FLAGS
    } else {
        flags
    };
    let creation_flags = CreationFlags::from_open_flags(flags)?;
    let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    debug!(
        "dirfd = {}, path = {:?}, flags = {}, mode = {}",
        dirfd, path, flags, mode
    );

    let file_handle = {
        let path = path.to_string_lossy();
        let fs_path = FsPath::from_fd_at(dirfd, path.as_ref(), EmptyPathStr::Reject)?;

        let fs_ref = ctx.thread_local.borrow_fs();
        let mask_mode = mode & !fs_ref.umask().get();

        // Access mode 3 is valid on Linux but unsupported here. Rejecting it
        // before reading the pathname would hide pathname errors.
        let open_args = OpenArgs::new(
            creation_flags,
            StatusFlags::from_bits_truncate(flags),
            AccessMode::from_u32(flags)?,
            InodeMode::from_bits_truncate(mask_mode),
        )?;

        let path_resolver = fs_ref.resolver().read();
        do_open(&path_resolver, &fs_path, open_args)?
    };

    let fd = {
        let file_table = ctx.thread_local.borrow_file_table();
        let fd_flags = if creation_flags.contains(CreationFlags::O_CLOEXEC) {
            FdFlags::CLOEXEC
        } else {
            FdFlags::empty()
        };
        file_table.lock_and_insert(file_handle.clone(), fd_flags)?
    };
    fs::vfs::notify::on_open(file_handle.common());
    Ok(SyscallReturn::Return(fd.into()))
}

pub(super) fn sys_open(
    path_addr: Vaddr,
    flags: u32,
    mode: u16,
    ctx: &Context,
) -> Result<SyscallReturn> {
    sys_openat(AT_FDCWD, path_addr, flags, mode, ctx)
}

pub(super) fn sys_creat(path_addr: Vaddr, mode: u16, ctx: &Context) -> Result<SyscallReturn> {
    let flags =
        AccessMode::O_WRONLY as u32 | CreationFlags::O_CREAT.bits() | CreationFlags::O_TRUNC.bits();
    sys_openat(AT_FDCWD, path_addr, flags, mode, ctx)
}

fn do_open(
    path_resolver: &PathResolver,
    fs_path: &FsPath,
    open_args: OpenArgs,
) -> Result<Arc<dyn FileLike>> {
    if open_args.is_tmpfile() {
        return do_open_tmpfile(path_resolver, fs_path, &open_args);
    }

    let lookup_res = if open_args.follow_tail_link() {
        path_resolver.lookup_unresolved(fs_path)?
    } else {
        path_resolver.lookup_unresolved_no_follow(fs_path)?
    };

    let file_handle: Arc<dyn FileLike> = match lookup_res {
        LookupResult::Resolved(path) => Arc::new(path.open(open_args)?),
        LookupResult::AtParent(result) => {
            if !open_args.creation_flags.contains(CreationFlags::O_CREAT) {
                return Err(errno!(ENOENT, "the file does not exist"));
            }
            if result.target_is_dir() {
                return Err(errno!(
                    EISDIR,
                    "O_CREAT is specified but the file is a directory"
                ));
            }

            let (parent, tail_name) = result.into_parent_and_basename();
            let new_path = parent.new_child(&tail_name, InodeType::File, open_args.inode_mode)?;
            fs::vfs::notify::on_create(&parent, || tail_name.clone());

            // Don't check access mode for newly created file.
            Arc::new(InodeHandle::new_unchecked_access(
                new_path,
                open_args.access_mode,
                open_args.status_flags,
            )?)
        }
    };

    Ok(file_handle)
}

fn do_open_tmpfile(
    path_resolver: &PathResolver,
    fs_path: &FsPath,
    open_args: &OpenArgs,
) -> Result<Arc<dyn FileLike>> {
    let dir_path = if open_args.follow_tail_link() {
        path_resolver.lookup(fs_path)?
    } else {
        path_resolver.lookup_no_follow(fs_path)?
    };

    // `O_EXCL` with `O_TMPFILE` is allowed by Linux, but it prevents the tmpfile
    // from being linked later by `linkat(..., AT_EMPTY_PATH)`.
    // Reference: <https://man7.org/linux/man-pages/man2/open.2.html>.
    let hard_linkability = if open_args.creation_flags.contains(CreationFlags::O_EXCL) {
        HardLinkability::Unlinkable
    } else {
        HardLinkability::Linkable
    };
    let tmpfile_path = dir_path.create_tmpfile(open_args.inode_mode, hard_linkability)?;

    Ok(Arc::new(InodeHandle::new_unchecked_access(
        tmpfile_path,
        open_args.access_mode,
        open_args.status_flags,
    )?))
}
