// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::socket::ReceiveBehavior;
use bitflags::bitflags;

bitflags! {
    /// Flags passed to socket send operations.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct SendFlags: i32 {
        const MSG_OOB       = 0x1;
        const MSG_DONTROUTE = 0x4;
        const MSG_PROBE     = 0x10;
        const MSG_DONTWAIT  = 0x40;
        const MSG_EOR       = 0x80;
        const MSG_FIN       = 0x200;
        const MSG_SYN       = 0x400;
        const MSG_CONFIRM   = 0x800;
        const MSG_RST       = 0x1000;
        const MSG_NOSIGNAL  = 0x4000;
        const MSG_MORE      = 0x8000;
        const MSG_BATCH     = 0x40000;
        const MSG_ZEROCOPY  = 0x4000000;
        const MSG_FASTOPEN  = 0x20000000;

        const SUPPORTED     = Self::MSG_DONTWAIT.bits();
    }
}

impl SendFlags {
    pub(crate) const fn is_all_supported(self) -> bool {
        Self::SUPPORTED.contains(self)
    }
}

bitflags! {
    /// Flags passed to or returned from socket receive operations.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct RecvFlags: i32 {
        const MSG_OOB          = SendFlags::MSG_OOB.bits();
        const MSG_PEEK         = 0x2;
        const MSG_CTRUNC       = 0x8;
        const MSG_TRUNC        = 0x20;
        const MSG_DONTWAIT     = SendFlags::MSG_DONTWAIT.bits();
        const MSG_EOR          = SendFlags::MSG_EOR.bits();
        const MSG_WAITALL      = 0x100;
        const MSG_ERRQUEUE     = 0x2000;
        const MSG_WAITFORONE   = 0x10000;
        const MSG_SOCK_DEVMEM  = 0x2000000;
        const MSG_CMSG_CLOEXEC = 0x40000000;

        const SUPPORTED        = RecvFlags::MSG_PEEK.bits()
            | RecvFlags::MSG_TRUNC.bits()
            | RecvFlags::MSG_DONTWAIT.bits();
    }
}

impl RecvFlags {
    pub(crate) const fn is_all_supported(self) -> bool {
        Self::SUPPORTED.contains(self)
    }

    /// Returns whether receive operations should consume or peek data.
    pub(crate) fn receive_behavior(self) -> ReceiveBehavior {
        if self.contains(Self::MSG_PEEK) {
            ReceiveBehavior::Peek
        } else {
            ReceiveBehavior::Recv
        }
    }
}

/// The flags of a send or receive operation that affect the operation's
/// blocking behavior.
pub(crate) trait OpFlags {
    /// Returns whether the operation must not block (`MSG_DONTWAIT`).
    fn is_dontwait(&self) -> bool;
}

impl OpFlags for SendFlags {
    fn is_dontwait(&self) -> bool {
        self.contains(Self::MSG_DONTWAIT)
    }
}

impl OpFlags for RecvFlags {
    fn is_dontwait(&self) -> bool {
        self.contains(Self::MSG_DONTWAIT)
    }
}

/// Represents operations that carry no flags.
pub(crate) struct NoFlags;

impl OpFlags for NoFlags {
    fn is_dontwait(&self) -> bool {
        false
    }
}
