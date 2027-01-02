// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::VecDeque, sync::Arc};
use core::sync::atomic::{AtomicUsize, Ordering};

use ostd::sync::SpinLock;

use super::{OwnedTcpPacket, TcpConnBecameDead, TcpConnectionBg, TcpPacket, TcpProcessResult};
use crate::{ext::Ext, iface::PollableIfaceMut, socket::TCP_RECV_BUF_LEN};

pub(super) struct DeferredRx {
    packets: SpinLock<VecDeque<OwnedTcpPacket>>,
    // The interface lock serializes queue operations. Keeping the byte count
    // outside the spin lock lets an uncontended receive skip that lock.
    bytes: AtomicUsize,
}

impl DeferredRx {
    pub(super) fn new() -> Self {
        Self {
            packets: SpinLock::new(VecDeque::new()),
            bytes: AtomicUsize::new(0),
        }
    }

    pub(super) fn clear(&self) {
        self.packets.lock().clear();
        self.bytes.store(0, Ordering::Relaxed);
    }

    fn push_back(&self, packet: TcpPacket<'_>) {
        let mut packets = self.packets.lock();

        let bytes = self.bytes.load(Ordering::Relaxed);
        let remaining = TCP_RECV_BUF_LEN - bytes;
        if let TcpPacket::Local(_, tcp) = &packet
            && size_of::<OwnedTcpPacket>() + tcp.payload.len() > remaining
        {
            return;
        }

        let Some(packet) = packet.into_owned() else {
            return;
        };
        let cost = packet.memory_usage();
        if cost > remaining {
            return;
        }

        packets.push_back(packet);
        self.bytes.store(bytes + cost, Ordering::Relaxed);
    }
}

impl<E: Ext> TcpConnectionBg<E> {
    pub(crate) fn has_deferred_rx(&self) -> bool {
        self.inner.deferred_rx.bytes.load(Ordering::Relaxed) != 0
    }

    /// Handles an incoming packet without waiting for the socket lock.
    pub(crate) fn process<'a>(
        self: &Arc<Self>,
        iface: &mut PollableIfaceMut<E>,
        packet: TcpPacket<'a>,
    ) -> (TcpProcessResult<'a>, TcpConnBecameDead) {
        if !self.has_deferred_rx()
            && let Some(mut socket) = self.inner.socket.try_lock()
        {
            let result = self.process_one(&mut socket, iface.context_mut(), packet);
            iface.update_next_poll(self, &socket);
            return result;
        }

        // Queue overflow is a silent drop. Returning `NotProcessed` could trigger a reset.
        self.inner.deferred_rx.push_back(packet);
        (TcpProcessResult::Processed(None), TcpConnBecameDead::FALSE)
    }

    /// Processes queued packets up to the first reply or unhandled packet.
    pub(crate) fn process_deferred(
        self: &Arc<Self>,
        iface: &mut PollableIfaceMut<E>,
        rx_budget: &mut usize,
    ) -> (TcpProcessResult<'static>, TcpConnBecameDead) {
        let Some(mut socket) = self.inner.socket.try_lock() else {
            // The foreground owner will reschedule the connection when it unlocks.
            return (TcpProcessResult::Processed(None), TcpConnBecameDead::FALSE);
        };

        let rx = &self.inner.deferred_rx;
        let mut packets = core::mem::take(&mut *rx.packets.lock());
        let mut bytes = rx.bytes.load(Ordering::Relaxed);

        let mut result = TcpProcessResult::Processed(None);
        let mut became_dead = TcpConnBecameDead::FALSE;
        while *rx_budget > 0
            && let Some(packet) = packets.pop_front()
        {
            bytes -= packet.memory_usage();
            *rx_budget -= 1;

            (result, became_dead) =
                self.process_one(&mut socket, iface.context_mut(), TcpPacket::Owned(packet));
            if *became_dead || !matches!(result, TcpProcessResult::Processed(None)) {
                break;
            }
        }

        if *became_dead {
            bytes = 0;
        } else if !packets.is_empty() {
            *rx.packets.lock() = packets;
        }
        rx.bytes.store(bytes, Ordering::Relaxed);

        iface.update_next_poll(self, &socket);
        (result, became_dead)
    }
}
