// SPDX-License-Identifier: MPL-2.0

use ostd::task::Task;

use crate::{
    fs::{
        file::{InodeMode, InodeType, Permission},
        vfs::path::{FsPath, Path},
    },
    prelude::*,
};

pub(crate) fn lookup_socket_file(path: &str) -> Result<Path> {
    let path = {
        let current = Task::current().unwrap();
        let fs_ref = current.as_thread_local().unwrap().borrow_fs();
        let path_resolver = fs_ref.resolver().read();
        let fs_path = FsPath::try_from(path)?;
        path_resolver.lookup(&fs_path)?
    };

    if path
        .inode()
        .check_permission(Permission::MAY_READ | Permission::MAY_WRITE)
        .is_err()
    {
        return Err(errno!(EACCES, "the socket file cannot be read or written"));
    }

    if path.type_() != InodeType::Socket {
        return Err(errno!(
            ECONNREFUSED,
            "the specified file is not a socket file"
        ));
    }

    Ok(path)
}

pub(crate) fn create_socket_file(path_name: &str) -> Result<Path> {
    let result = (|| {
        let current = Task::current().unwrap();
        let fs_ref = current.as_thread_local().unwrap().borrow_fs();
        let path_resolver = fs_ref.resolver().read();

        let fs_path = FsPath::try_from(path_name)?;
        let (parent, file_name) = path_resolver
            .lookup_unresolved_no_follow(&fs_path)?
            .into_parent_and_filename()?;

        // As documented in unix(7), the socket file is created with
        // mode 0777 minus the umask.
        let inode_mode = {
            let mask_mode = 0o777 & !fs_ref.umask().get();
            InodeMode::from_bits_truncate(mask_mode)
        };
        parent.new_child(&file_name, InodeType::Socket, inode_mode)
    })();

    result.map_err(|err| {
        if err.error() == Errno::EEXIST {
            errno!(EADDRINUSE, "the socket file already exists")
        } else {
            err
        }
    })
}
