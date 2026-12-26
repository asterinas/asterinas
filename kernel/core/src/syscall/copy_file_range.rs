// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::{
        self,
        file::{
            InodeType, SeekFrom, StatusFlags,
            file_table::{RawFileDesc, WithFileTable},
        },
    },
    prelude::*,
};

pub(super) fn sys_copy_file_range(
    fd_in: RawFileDesc,
    off_in_addr: Vaddr,
    fd_out: RawFileDesc,
    off_out_addr: Vaddr,
    len: usize,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let (in_file, out_file) = ctx
        .thread_local
        .borrow_file_table_mut()
        .read_with(|inner| {
            let in_file = inner.get_file(fd_in.try_into()?)?.clone();
            let out_file = inner.get_file(fd_out.try_into()?)?.clone();
            Ok::<_, Error>((in_file, out_file))
        })?;

    let in_off_arg = if off_in_addr == 0 {
        None
    } else {
        Some(ctx.user_space().read_val::<i64>(off_in_addr)?)
    };
    let out_off_arg = if off_out_addr == 0 {
        None
    } else {
        Some(ctx.user_space().read_val::<i64>(off_out_addr)?)
    };

    if flags != 0 {
        return Err(errno!(EINVAL, "flags must be zero"));
    }

    // Reference: <https://man7.org/linux/man-pages/man2/copy_file_range.2.html>.
    let in_type = in_file.path().type_();
    let out_type = out_file.path().type_();
    if in_type == InodeType::Dir || out_type == InodeType::Dir {
        return Err(errno!(EISDIR, "directories cannot be copied"));
    }
    if in_type != InodeType::File || out_type != InodeType::File {
        return Err(errno!(EINVAL, "only regular files can be copied"));
    }
    if !in_file.access_mode().is_readable()
        || !out_file.access_mode().is_writable()
        || out_file.status_flags().contains(StatusFlags::O_APPEND)
    {
        return Err(errno!(EBADF, "invalid access mode"));
    }

    let pos_in = match in_off_arg {
        Some(off) => off,
        None => in_file.seek(SeekFrom::Current(0))? as i64,
    };
    let pos_out = match out_off_arg {
        Some(off) => off,
        None => out_file.seek(SeekFrom::Current(0))? as i64,
    };
    if pos_in < 0 || pos_out < 0 {
        return Err(errno!(EINVAL, "the offsets cannot be negative"));
    }

    // Match `rw_verify_area()`, which rejects lengths that do not fit in a
    // signed size.
    if (len as isize) < 0 {
        return Err(errno!(EINVAL, "the length is too large"));
    }
    let (pos_in_u64, pos_out_u64, len_u64) = (pos_in as u64, pos_out as u64, len as u64);
    if pos_in_u64.checked_add(len_u64).is_none() || pos_out_u64.checked_add(len_u64).is_none() {
        return Err(errno!(EOVERFLOW, "the offsets overflow"));
    }

    // Shorten the copy to EOF.
    let in_size = in_file.path().size();
    let count = if pos_in_u64 >= in_size as u64 {
        0
    } else {
        len.min(in_size.saturating_sub(pos_in as usize))
    };

    // Don't allow overlapped copying within the same file.
    if Arc::ptr_eq(in_file.path().inode(), out_file.path().inode())
        && pos_in_u64 < pos_out_u64 + count as u64
        && pos_out_u64 < pos_in_u64 + count as u64
    {
        return Err(errno!(EINVAL, "the copy ranges overlap"));
    }

    const MAX_RW_COUNT: usize = 0x7fff_f000;
    let count = count.min(MAX_RW_COUNT);
    let mut buffer = vec![0u8; PAGE_SIZE].into_boxed_slice();
    let mut total = 0;
    while total < count {
        let chunk_len = (count - total).min(buffer.len());
        let read_res = match in_off_arg {
            Some(_) => in_file.read_bytes_at(pos_in as usize + total, &mut buffer[..chunk_len]),
            None => in_file.read_bytes(&mut buffer[..chunk_len]),
        };
        let read_len = match read_res {
            Ok(0) => break,
            Ok(len) => len,
            Err(error) => {
                if total > 0 {
                    break;
                }
                return Err(error);
            }
        };

        let write_res = match out_off_arg {
            Some(_) => out_file.write_bytes_at(pos_out as usize + total, &buffer[..read_len]),
            None => out_file.write_bytes(&buffer[..read_len]),
        };
        let write_len = match write_res {
            Ok(len) => len,
            Err(error) => {
                if total > 0 {
                    break;
                }
                return Err(error);
            }
        };

        total += write_len;
        if write_len < read_len {
            break;
        }
    }

    if total > 0 {
        if in_off_arg.is_some() {
            ctx.user_space()
                .write_val(off_in_addr, &(pos_in + total as i64))?;
        } else {
            in_file.seek(SeekFrom::Start(pos_in as usize + total))?;
        }
        if out_off_arg.is_some() {
            ctx.user_space()
                .write_val(off_out_addr, &(pos_out + total as i64))?;
        } else {
            out_file.seek(SeekFrom::Start(pos_out as usize + total))?;
        }
        fs::vfs::notify::on_access(&in_file);
        fs::vfs::notify::on_modify(&out_file);
    }

    Ok(SyscallReturn::Return(total as _))
}
