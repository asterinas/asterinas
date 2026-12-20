// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs,
    fs::file::{
        FileLike, InodeHandle, InodeType,
        file_table::{RawFileDesc, get_file_fast},
    },
    prelude::*,
    process::ResourceType,
};

pub(super) fn sys_write(
    raw_fd: RawFileDesc,
    user_buf_ptr: Vaddr,
    user_buf_len: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!(
        "raw_fd = {}, user_buf_ptr = 0x{:x}, user_buf_len = 0x{:x}",
        raw_fd, user_buf_ptr, user_buf_len
    );

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);

    // According to <https://man7.org/linux/man-pages/man2/write.2.html>, if
    // the user specified an empty buffer, we should detect errors by checking
    // the file descriptor. If no errors detected, return 0 successfully.
    let user_buf_len = limit_write_len(&file, user_buf_len, ctx)?;

    let write_len = {
        if user_buf_len != 0 {
            let user_space = ctx.user_space();
            let mut reader = user_space.reader(user_buf_ptr, user_buf_len)?;
            file.write(&mut reader)
        } else {
            file.write_bytes(&[])
        }
    }?;

    if write_len > 0 {
        fs::vfs::notify::on_modify(&file);
    }
    Ok(SyscallReturn::Return(write_len as _))
}

/// Limits a write to a regular file so that it does not pass `RLIMIT_FSIZE`.
///
/// This mirrors Linux's `generic_write_checks()`: a write starting at or beyond
/// the limit fails with `EFBIG`, while a write that crosses the limit is
/// truncated to it, so the caller sees a short write.
fn limit_write_len(file: &Arc<dyn FileLike>, len: usize, ctx: &Context) -> Result<usize> {
    let Some(inode_handle) = file.downcast_ref::<InodeHandle>() else {
        return Ok(len);
    };
    if inode_handle.path().type_() != InodeType::File {
        return Ok(len);
    }

    let limit = ctx
        .process
        .resource_limits()
        .get_rlimit(ResourceType::RLIMIT_FSIZE)
        .get_cur() as usize;
    let offset = inode_handle.offset();

    if offset >= limit {
        return Err(errno!(EFBIG, "the file size limit is reached"));
    }

    Ok(len.min(limit - offset))
}
