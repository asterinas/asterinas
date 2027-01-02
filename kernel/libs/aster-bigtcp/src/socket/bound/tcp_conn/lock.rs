// SPDX-License-Identifier: MPL-2.0

use alloc::sync::Arc;
use core::{
    mem::DropGuard,
    ops::{Deref, DerefMut},
};

use ostd::sync::{Mutex, MutexGuard};

use super::{RawTcpSocketExt, TcpConnectionBg};
use crate::{
    ext::Ext,
    iface::{PollableIfaceMut, ScheduleNextPoll},
    socket::NeedIfacePoll,
};

pub(super) struct SocketLock<E: Ext>(Mutex<RawTcpSocketExt<E>>);

impl<E: Ext> SocketLock<E> {
    pub(super) fn new(socket: RawTcpSocketExt<E>) -> Self {
        Self(Mutex::new(socket))
    }

    pub(super) fn try_lock(&self) -> Option<MutexGuard<'_, RawTcpSocketExt<E>>> {
        self.0.try_lock()
    }
}

impl<E: Ext> TcpConnectionBg<E> {
    pub(super) fn lock<'a>(
        self: &'a Arc<Self>,
    ) -> ForegroundGuard<'a, E, impl FnOnce(LockedSocket<'a, E>)> {
        let locked = LockedSocket {
            conn: self,
            socket: self.inner.socket.0.lock(),
        };
        ForegroundGuard(DropGuard::new(locked, LockedSocket::unlock_and_schedule))
    }
}

/// A connection guard that schedules a background poll on drop if needed.
pub(super) struct ForegroundGuard<'a, E: Ext, F: FnOnce(LockedSocket<'a, E>)>(
    DropGuard<LockedSocket<'a, E>, F>,
);

impl<'a, E: Ext, F: FnOnce(LockedSocket<'a, E>)> ForegroundGuard<'a, E, F> {
    /// Releases the socket and returns whether the caller needs to poll the interface.
    pub(super) fn unlock_for_poll(self) -> NeedIfacePoll {
        let locked = DropGuard::dismiss(self.0);
        let mut interface = locked.conn.bound.iface().common().interface();
        locked.release(&mut interface.as_mut())
    }
}

impl<'a, E: Ext, F: FnOnce(LockedSocket<'a, E>)> Deref for ForegroundGuard<'a, E, F> {
    type Target = RawTcpSocketExt<E>;

    fn deref(&self) -> &Self::Target {
        &self.0.socket
    }
}

impl<'a, E: Ext, F: FnOnce(LockedSocket<'a, E>)> DerefMut for ForegroundGuard<'a, E, F> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0.socket
    }
}

pub(super) struct LockedSocket<'a, E: Ext> {
    conn: &'a Arc<TcpConnectionBg<E>>,
    socket: MutexGuard<'a, RawTcpSocketExt<E>>,
}

impl<E: Ext> LockedSocket<'_, E> {
    fn unlock_and_schedule(self) {
        let iface = self.conn.bound.iface();
        let sched = iface.sched_poll();
        let should_wake_poller = {
            let mut interface = iface.common().interface();
            let need_poll = self.release(&mut interface.as_mut());
            *need_poll && *sched.schedule_next_poll(Some(0))
        };

        if should_wake_poller {
            sched.wake_poller();
        }
    }

    fn release(self, iface: &mut PollableIfaceMut<E>) -> NeedIfacePoll {
        // Keep the interface locked until the mutex is released. Otherwise the
        // poller could defer a packet after we checked the queue and miss the wakeup.
        iface.update_next_poll(self.conn, &self.socket)
    }
}
