// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::file::{
        file_table::{RawFileDesc, get_file_fast},
        flock::{FlockItem, FlockType},
    },
    prelude::*,
};

pub(super) fn sys_flock(raw_fd: RawFileDesc, ops: i32, ctx: &Context) -> Result<SyscallReturn> {
    debug!("flock: raw_fd: {}, ops: {:?}", raw_fd, ops);

    // The legacy `LOCK_MAND` mode has been removed from Linux, which silently
    // ignores any request carrying this bit and returns 0 without touching any
    // lock (see `fs/locks.c`). Mirror that before resolving the file descriptor.
    if (ops & FlockOps::LOCK_MAND) != 0 {
        return Ok(SyscallReturn::Return(0));
    }

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    let inode_file = file.as_inode_handle_or_err()?;
    let ops: FlockOps = FlockOps::from_i32(ops)?;
    if ops.contains(FlockOps::LOCK_UN) {
        inode_file.unlock_flock()?;
    } else {
        let is_nonblocking = ops.contains(FlockOps::LOCK_NB);
        let flock = {
            let type_ = FlockType::from(ops);
            FlockItem::new(&file, type_)
        };
        inode_file.set_flock(flock, is_nonblocking)?;
    }
    Ok(SyscallReturn::Return(0))
}

impl From<FlockOps> for FlockType {
    fn from(ops: FlockOps) -> Self {
        if ops.contains(FlockOps::LOCK_EX) {
            Self::ExclusiveLock
        } else if ops.contains(FlockOps::LOCK_SH) {
            Self::SharedLock
        } else {
            panic!("invalid flockops");
        }
    }
}

bitflags! {
    #[derive(Clone, Copy, Debug)]
    struct FlockOps: i32 {
        /// Shared lock
        const LOCK_SH = 1;
        /// Exclusive lock
        const LOCK_EX = 2;
        // Or'd with one of the above to prevent blocking
        const LOCK_NB = 4;
        // Remove lock
        const LOCK_UN = 8;
    }
}

impl FlockOps {
    /// The legacy `LOCK_MAND` flag (0x20), whose support has been removed.
    ///
    /// Linux ignores it at the syscall entry, so it is deliberately kept out of
    /// the `bitflags` set above: requests carrying this bit must never be parsed
    /// into `FlockOps` and never reach the lock-acquisition path.
    const LOCK_MAND: i32 = 0x20;

    fn from_i32(bits: i32) -> Result<Self> {
        if let Some(ops) = Self::from_bits(bits) {
            if ops.contains(Self::LOCK_SH) {
                if ops.contains(Self::LOCK_EX) || ops.contains(Self::LOCK_UN) {
                    return Err(errno!(EINVAL, "invalid operation"));
                }
            } else if ops.contains(Self::LOCK_EX) {
                if ops.contains(Self::LOCK_UN) {
                    return Err(errno!(EINVAL, "invalid operation"));
                }
            } else if !ops.contains(Self::LOCK_UN) {
                return Err(errno!(EINVAL, "invalid operation"));
            }
            Ok(ops)
        } else {
            Err(errno!(EINVAL, "invalid operation"))
        }
    }
}
