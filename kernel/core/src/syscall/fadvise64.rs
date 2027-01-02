// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::file::{
        InodeType,
        file_table::{RawFileDesc, get_file_fast},
    },
    prelude::*,
};

#[repr(i32)]
#[derive(Debug, TryFromInt)]
enum FadviseBehavior {
    Normal = 0,
    Random = 1,
    Sequential = 2,
    Willneed = 3,
    Dontneed = 4,
    Noreuse = 5,
}

pub(super) fn sys_fadvise64(
    raw_fd: RawFileDesc,
    offset: usize,
    len: usize,
    advice: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let behavior = FadviseBehavior::try_from(advice)
        .map_err(|_| errno!(EINVAL, "invalid fadvise behavior:"))?;

    debug!(
        "raw_fd={}, offset={}, len={}, behavior={:?}",
        raw_fd, offset, len, behavior
    );

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);

    // A FIFO has no page cache to advise on, so Linux reports `ESPIPE`.
    if file.path().type_() == InodeType::NamedPipe {
        return Err(errno!(ESPIPE, "the file is a FIFO file"));
    }

    match behavior {
        FadviseBehavior::Normal => {
            warn!("POSIX_FADV_NORMAL is ignored");
        }
        FadviseBehavior::Random => {
            warn!("POSIX_FADV_RANDOM is ignored");
        }
        FadviseBehavior::Sequential => {
            warn!("POSIX_FADV_SEQUENTIAL is ignored");
        }
        FadviseBehavior::Willneed => {
            warn!("POSIX_FADV_WILLNEED is ignored");
        }
        FadviseBehavior::Dontneed => {
            warn!("POSIX_FADV_DONTNEED is ignored");
        }
        FadviseBehavior::Noreuse => {
            warn!("POSIX_FADV_NOREUSE is ignored");
        }
    }

    Ok(SyscallReturn::Return(0))
}
