// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs,
    fs::file::{
        WriteAppendMode,
        file_table::{RawFileDesc, get_file_fast},
    },
    prelude::*,
    util::VmReaderArray,
};

pub(super) fn sys_writev(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let res = do_sys_writev(
        raw_fd,
        io_vec_ptr,
        io_vec_count,
        WriteAppendMode::UseFileStatus,
        ctx,
    )?;
    Ok(SyscallReturn::Return(res as _))
}

pub(super) fn sys_pwritev(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    offset_low: u64,
    _offset_high: u64,
    ctx: &Context,
) -> Result<SyscallReturn> {
    // On 64-bit platforms, Linux assumes the `offset_low` contains the full
    // 64-bit offset.
    // Reference: <https://elixir.bootlin.com/linux/v6.16.9/source/fs/read_write.c#L1114-L1118>.
    let offset = offset_low.cast_signed();
    let res = do_sys_pwritev(
        raw_fd,
        io_vec_ptr,
        io_vec_count,
        offset,
        WriteAppendMode::UseFileStatus,
        ctx,
    )?;
    Ok(SyscallReturn::Return(res as _))
}

pub(super) fn sys_pwritev2(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    offset_low: u64,
    _offset_high: u64,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    // On 64-bit platforms, Linux assumes the `offset_low` contains the full
    // 64-bit offset.
    // Reference: <https://elixir.bootlin.com/linux/v6.16.9/source/fs/read_write.c#L1114-L1118>.
    let offset = offset_low.cast_signed();
    let flags = match RWFFlag::from_bits(flags) {
        Some(flags) => flags,
        None => return Err(errno!(EOPNOTSUPP, "unsupported flags")),
    };
    if flags.contains(RWFFlag::RWF_APPEND | RWFFlag::RWF_NOAPPEND) {
        return Err(errno!(EINVAL, "conflicting append flags"));
    }
    let append_mode = flags.append_mode();
    let res = if offset == -1 {
        do_sys_writev(raw_fd, io_vec_ptr, io_vec_count, append_mode, ctx)?
    } else {
        do_sys_pwritev(raw_fd, io_vec_ptr, io_vec_count, offset, append_mode, ctx)?
    };
    Ok(SyscallReturn::Return(res as _))
}

fn do_sys_pwritev(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    offset: i64,
    append_mode: WriteAppendMode,
    ctx: &Context,
) -> Result<usize> {
    debug!(
        "raw_fd = {}, io_vec_ptr = 0x{:x}, io_vec_counter = 0x{:x}, offset = 0x{:x}",
        raw_fd, io_vec_ptr, io_vec_count, offset
    );

    if offset < 0 {
        return Err(errno!(EINVAL, "offset cannot be negative"));
    }

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);

    let user_space = ctx.user_space();
    let mut reader_array = VmReaderArray::from_user_io_vecs(&user_space, io_vec_ptr, io_vec_count)?;

    // Probe with a zero-length write so that unsupported files (e.g., pipes)
    // still return the correct errno even when all buffers are empty.
    if reader_array.readers_mut().is_empty() {
        let empty = [0u8; 0];
        let mut reader = VmReader::from(empty.as_slice()).to_fallible();
        file.write_with_flags(Some(offset as usize), &mut reader, append_mode)?;
        return Ok(0);
    }

    let mut total_len: usize = 0;
    let mut cur_offset = offset as usize;

    for reader in reader_array.readers_mut() {
        debug_assert!(reader.has_remain());

        // TODO: According to the man page
        // at <https://man7.org/linux/man-pages/man2/readv.2.html>,
        // writev must be atomic,
        // but the current implementation does not ensure atomicity.
        // A suitable fix would be to add a `writev` method for the `FileLike` trait,
        // allowing each subsystem to implement atomicity.
        match file.write_with_flags(Some(cur_offset), reader, append_mode) {
            Ok(write_len) => {
                total_len += write_len;
                cur_offset += write_len;
            }
            Err(_) if total_len > 0 => break,
            Err(err) => return Err(err),
        }
        if reader.has_remain() {
            // Partial write, maybe errors in the middle
            break;
        }
    }
    if total_len > 0 {
        fs::vfs::notify::on_modify(&file);
    }

    Ok(total_len)
}

fn do_sys_writev(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    append_mode: WriteAppendMode,
    ctx: &Context,
) -> Result<usize> {
    debug!(
        "raw_fd = {}, io_vec_ptr = 0x{:x}, io_vec_counter = 0x{:x}",
        raw_fd, io_vec_ptr, io_vec_count
    );

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);

    let mut total_len = 0;

    let user_space = ctx.user_space();
    let mut reader_array = VmReaderArray::from_user_io_vecs(&user_space, io_vec_ptr, io_vec_count)?;
    for reader in reader_array.readers_mut() {
        debug_assert!(reader.has_remain());

        // TODO: According to the man page
        // at <https://man7.org/linux/man-pages/man2/readv.2.html>,
        // writev must be atomic,
        // but the current implementation does not ensure atomicity.
        // A suitable fix would be to add a `writev` method for the `FileLike` trait,
        // allowing each subsystem to implement atomicity.
        match file.write_with_flags(None, reader, append_mode) {
            Ok(write_len) => total_len += write_len,
            Err(_) if total_len > 0 => break,
            Err(err) => return Err(err),
        }
        if reader.has_remain() {
            // Partial write, maybe errors in the middle
            break;
        }
    }
    if total_len > 0 {
        fs::vfs::notify::on_modify(&file);
    }

    Ok(total_len)
}

bitflags! {
    #[derive(Clone, Copy, Debug)]
    struct RWFFlag: u32 {
        const RWF_DSYNC    = 0x00000001;
        const RWF_HIPRI    = 0x00000002;
        const RWF_SYNC     = 0x00000004;
        const RWF_NOWAIT   = 0x00000008;
        const RWF_APPEND   = 0x00000010;
        const RWF_NOAPPEND = 0x00000020;
    }
}

impl RWFFlag {
    fn append_mode(self) -> WriteAppendMode {
        if self.contains(Self::RWF_APPEND) {
            WriteAppendMode::Append
        } else if self.contains(Self::RWF_NOAPPEND) {
            WriteAppendMode::NoAppend
        } else {
            WriteAppendMode::UseFileStatus
        }
    }
}
