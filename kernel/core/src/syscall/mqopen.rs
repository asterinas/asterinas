// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::{SyscallReturn, constants::MAX_FILENAME_LEN};
use crate::{
    fs::{
        file::{
            AccessMode, CreationFlags, InodeMode, StatusFlags,
            file_table::{FdFlags, FileTableInsert},
        },
        mqueuefs::MqueueFs,
    },
    ipc::mqueue::posix::{self, MqAttr},
    prelude::*,
};

pub(super) fn sys_mqopen(
    name_addr: Vaddr,
    oflag: i32,
    mode: u16,
    attr_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    // glibc and musl can delete '/' at the beginning of the name string.
    // Name validation (empty names and '/') is delegated to `mqueue::posix`.
    let name = ctx.user_space().read_cstring(name_addr, MAX_FILENAME_LEN)?;
    let name = name.to_string_lossy();

    let creation_flags = CreationFlags::from_bits_truncate(oflag as u32);
    let access_mode = AccessMode::from_u32(oflag as u32)?;
    let status_flags = StatusFlags::from_bits_truncate(oflag as u32);

    let create = if creation_flags.contains(CreationFlags::O_CREAT) {
        let mode =
            InodeMode::from_bits_truncate(mode & !ctx.thread_local.borrow_fs().umask().get());
        Some((
            mode,
            read_attr(ctx, attr_addr)?,
            creation_flags.contains(CreationFlags::O_EXCL),
        ))
    } else {
        None
    };
    let fd =
        MqueueFs::singleton()?.open_queue(&name, create, access_mode, status_flags, |file| {
            ctx.thread_local
                .borrow_file_table()
                .lock_and_insert(file, FdFlags::CLOEXEC)
        })?;

    Ok(SyscallReturn::Return(fd.into()))
}

/// Reads `struct mq_attr` from user space.
///
/// A null `attr` pointer means that the queue should be created with the
/// default attributes, which are bounded by the mqueue sysctls.
fn read_attr(ctx: &Context, attr_addr: Vaddr) -> Result<MqAttr> {
    if attr_addr == 0 {
        return Ok(MqAttr {
            mq_maxmsg: posix::msg_default().min(posix::msg_max()),
            mq_msgsize: posix::msgsize_default().min(posix::msgsize_max()),
            ..MqAttr::default()
        });
    }
    Ok(ctx.user_space().read_val::<MqAttr>(attr_addr)?)
}
