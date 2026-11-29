// SPDX-License-Identifier: MPL-2.0

use crate::{
    prelude::*,
    process::{Gid, Pid, Uid},
};

/// `struct ucred` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.15/source/include/linux/socket.h#L183>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Pod)]
pub(crate) struct CUserCred {
    pid: Pid,
    uid: Uid,
    gid: Gid,
}

impl CUserCred {
    pub(in crate::net) const fn new(pid: Pid, uid: Uid, gid: Gid) -> Self {
        Self { pid, uid, gid }
    }

    /// Creates credentials for a message sent by the kernel.
    ///
    /// The kernel has no PID, and kernel-originated Netlink messages carry the root UID and GID.
    /// Reference: <https://elixir.bootlin.com/linux/v6.15/source/lib/kobject_uevent.c#L299-L301>.
    pub(in crate::net) const fn new_kernel() -> Self {
        Self::new(0, Uid::new_root(), Gid::new_root())
    }

    pub(in crate::net) const fn new_invalid() -> Self {
        Self::new(0, Uid::INVALID, Gid::INVALID)
    }

    pub(in crate::net) fn new_overflow() -> Self {
        Self::new(0, Uid::new_overflow(), Gid::new_overflow())
    }
}
