// SPDX-License-Identifier: MPL-2.0

use alloc::{
    collections::{btree_set::BTreeSet, vec_deque::VecDeque},
    sync::Arc,
    vec::Vec,
};
use core::{
    borrow::Borrow,
    sync::atomic::{AtomicU64, Ordering},
};

use smoltcp::iface::Route;

use crate::{
    ext::Ext,
    iface::common::TxPacketWithDst,
    packet::{NetworkLayer, TxPacket},
    socket::{NeedIfacePoll, TcpConnectionBg, UdpSocketBg},
};

/// An interface with auxiliary data that makes it pollable.
///
/// This is used, for example, when updating a socket's next poll time and finding a socket to
/// poll.
pub(crate) struct PollableIface<E: Ext> {
    interface: smoltcp::iface::Interface,
    pending: PendingSet<E>,
}

impl<E: Ext> PollableIface<E> {
    pub(super) fn new(interface: smoltcp::iface::Interface) -> Self {
        Self {
            interface,
            pending: PendingSet::new(),
        }
    }

    pub(super) fn as_mut(&mut self) -> PollableIfaceMut<'_, E> {
        PollableIfaceMut {
            context: self.interface.context(),
            pending: &mut self.pending,
        }
    }

    pub(super) fn ipv4_cidr(&self) -> Option<smoltcp::wire::Ipv4Cidr> {
        self.interface.ip_addrs().iter().find_map(|cidr| {
            if let smoltcp::wire::IpCidr::Ipv4(ipv4_cidr) = cidr {
                Some(*ipv4_cidr)
            } else {
                None
            }
        })
    }

    /// Replaces the IPv4 CIDR of this interface.
    ///
    /// Note: Asterinas currently models a single IPv4 CIDR per interface (see the
    /// FIXME on the address accessors in iface.rs), so any existing IPv4 CIDR is
    /// removed first. IPv6 CIDRs are left untouched.
    pub(super) fn set_ipv4_cidr(&mut self, cidr: smoltcp::wire::Ipv4Cidr) -> bool {
        let mut pushed = true;
        self.interface.update_ip_addrs(|ip_addrs| {
            let mut index = 0;
            while index < ip_addrs.len() {
                if matches!(ip_addrs[index], smoltcp::wire::IpCidr::Ipv4(_)) {
                    ip_addrs.remove(index);
                } else {
                    index += 1;
                }
            }
            pushed = ip_addrs.push(smoltcp::wire::IpCidr::Ipv4(cidr)).is_ok();
        });
        pushed
    }

    pub(super) fn ipv6_cidr(&self) -> Option<smoltcp::wire::Ipv6Cidr> {
        self.interface.ip_addrs().iter().find_map(|cidr| {
            if let smoltcp::wire::IpCidr::Ipv6(ipv6_cidr) = cidr {
                Some(*ipv6_cidr)
            } else {
                None
            }
        })
    }

    pub(super) fn routes(&mut self) -> Vec<Route> {
        let mut routes = Vec::new();
        self.interface.routes_mut().update(|route_entries| {
            routes.extend(route_entries.iter().copied());
        });
        routes
    }

    /// Returns the next poll time.
    pub(super) fn next_poll_at_ms(&self) -> Option<u64> {
        self.pending.next_poll_at_ms()
    }

    pub(super) fn enqueue_udp_local(
        &mut self,
        socket: Arc<UdpSocketBg<E>>,
        pkt: TxPacket<NetworkLayer>,
    ) {
        self.pending.udp_local.push_back((socket, pkt));
    }

    pub(super) fn enqueue_udp_out(&mut self, socket: Arc<UdpSocketBg<E>>, pkt: TxPacketWithDst) {
        self.pending.udp_out.push_back((socket, pkt));
    }
}

impl<E: Ext> PollableIface<E> {
    /// Returns the `smoltcp` context for passing to the `smoltcp` APIs.
    pub(crate) fn context_mut(&mut self) -> &mut smoltcp::iface::Context {
        self.interface.context()
    }

    /// Updates the next poll time of `socket` to `poll_at`.
    ///
    /// This method (or [`PollableIfaceMut::update_next_poll_at_ms`]) should be called after network or
    /// user events that change the poll time occur.
    pub(crate) fn update_next_poll_at_ms(
        &mut self,
        socket: &Arc<TcpConnectionBg<E>>,
        poll_at: smoltcp::socket::PollAt,
    ) -> NeedIfacePoll {
        self.pending.update_next_poll_at_ms(socket, poll_at)
    }

    /// Maps an address to the local unicast address if it is a broadcast address.
    ///
    /// For example, if the interface is configured with the address `10.0.2.15/24`, this method
    ///  - will return `10.0.2.15` for `10.0.2.255`, and
    ///  - will return the original address for `10.0.2.15` and `10.0.2.16`.
    ///
    /// Note: "local" means that the IP address belongs to the local interface, not to be confused
    /// with the localhost IP (`127.0.0.1`).
    pub(crate) fn map_broadcast_to_local(
        &self,
        addr: smoltcp::wire::IpAddress,
    ) -> smoltcp::wire::IpAddress {
        use smoltcp::wire::IpAddress;

        if let IpAddress::Ipv4(addr_v4) = addr
            && let Some(cidr_v4) = self.ipv4_cidr()
            && cidr_v4.broadcast() == Some(addr_v4)
        {
            return IpAddress::Ipv4(cidr_v4.address());
        }

        addr
    }
}

/// A mutable reference to a [`PollableIface`].
///
/// This type is reconstructed from mutable references to fields in [`PollableIface`], since the fields
/// must be broken into individual fields during interface polling due to limitations of the
/// [`smoltcp`] APIs.
pub(crate) struct PollableIfaceMut<'a, E: Ext> {
    context: &'a mut smoltcp::iface::Context,
    pending: &'a mut PendingSet<E>,
}

// FIXME: We provide `new()` and `inner_mut()` as `pub(crate)` methods because it's necessary to
// allow the Rust compiler to check the lifetime for separate fields. We should find better ways to
// avoid these `pub(crate)` methods in the future.
impl<'a, E: Ext> PollableIfaceMut<'a, E> {
    pub(crate) fn new(
        context: &'a mut smoltcp::iface::Context,
        pending: &'a mut PendingSet<E>,
    ) -> Self {
        Self { context, pending }
    }

    pub(crate) fn inner_mut(&mut self) -> (&mut smoltcp::iface::Context, &mut PendingSet<E>) {
        (self.context, self.pending)
    }
}

impl<E: Ext> PollableIfaceMut<'_, E> {
    pub(super) fn pop_pending_tcp(&mut self) -> Option<Arc<TcpConnectionBg<E>>> {
        let now = self.context.now.total_millis() as u64;
        self.pending.pop_tcp_before_now(now)
    }

    pub(super) fn pop_pending_udp_local(&mut self) -> Option<TxPacket<NetworkLayer>> {
        let (socket, packet) = self.pending.udp_local.pop_front()?;
        socket.unaccount_send_buffer(packet.memory_usage());
        Some(packet)
    }

    pub(super) fn pop_pending_udp_out(&mut self) -> Option<TxPacketWithDst> {
        let (socket, packet) = self.pending.udp_out.pop_front()?;
        socket.unaccount_send_buffer(packet.packet.memory_usage());
        Some(packet)
    }
}

impl<E: Ext> PollableIfaceMut<'_, E> {
    /// Returns an immutable reference to the `smoltcp` context.
    pub(crate) fn context(&self) -> &smoltcp::iface::Context {
        self.context
    }

    /// Returns the `smoltcp` context for passing to the `smoltcp` APIs.
    pub(crate) fn context_mut(&mut self) -> &mut smoltcp::iface::Context {
        self.context
    }

    /// Updates the next poll time of `socket` to `poll_at`.
    ///
    /// This method (or [`PollableIface::update_next_poll_at_ms`]) should be called after network
    /// or user events that change the poll time occur.
    pub(crate) fn update_next_poll_at_ms(
        &mut self,
        socket: &Arc<TcpConnectionBg<E>>,
        poll_at: smoltcp::socket::PollAt,
    ) -> NeedIfacePoll {
        self.pending.update_next_poll_at_ms(socket, poll_at)
    }
}

/// A key to sort sockets by their next poll time.
pub(crate) struct PollKey {
    next_poll_at_ms: AtomicU64,
    id: usize,
}

impl PartialEq for PollKey {
    fn eq(&self, other: &Self) -> bool {
        self.next_poll_at_ms.load(Ordering::Relaxed)
            == other.next_poll_at_ms.load(Ordering::Relaxed)
            && self.id == other.id
    }
}
impl Eq for PollKey {}
impl PartialOrd for PollKey {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for PollKey {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.next_poll_at_ms
            .load(Ordering::Relaxed)
            .cmp(&other.next_poll_at_ms.load(Ordering::Relaxed))
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PollKey {
    /// A value indicating that an immediate poll is required.
    const IMMEDIATE_VAL: u64 = 0;
    /// A value indicating that no poll is required.
    const INACTIVE_VAL: u64 = u64::MAX;

    /// Creates a new [`PollKey`].
    ///
    /// `id` must be a unique identifier for the associated socket, as it will be used to locate
    /// the socket to update its next poll time. This is usually done using the address of the
    /// [`Arc`] socket (see [`Arc::as_ptr`]).
    ///
    /// [`Arc`]: alloc::sync::Arc
    /// [`Arc::as_ptr`]: alloc::sync::Arc::as_ptr
    pub(crate) fn new(id: usize) -> Self {
        Self {
            next_poll_at_ms: AtomicU64::new(Self::INACTIVE_VAL),
            id,
        }
    }

    /// Returns whether the next poll is active.
    ///
    /// The next poll is active if there are packets to send or a timer is set, in which case the
    /// socket will live in the pending queue.
    pub(crate) fn is_active(&self) -> bool {
        self.next_poll_at_ms.load(Ordering::Relaxed) != Self::INACTIVE_VAL
    }
}

/// Socket actions to be carried out in the next poll or at a later time.
///
/// For TCP sockets, they're recorded here if they have actions to be done in future polls. The
/// recorded sockets are sorted by poll time.
///
/// For UDP sockets, they're recorded with the UDP packets to be sent in the next poll.
pub(crate) struct PendingSet<E: Ext> {
    tcp: BTreeSet<PendingTcpConn<E>>,

    /// UDP packets that are only sent to local addresses.
    ///
    /// For those packets, checksum computation and verification are skipped.
    udp_local: VecDeque<(Arc<UdpSocketBg<E>>, TxPacket<NetworkLayer>)>,
    /// UDP packets that may be sent to remote addresses.
    ///
    /// For those packets, checksum computation and verification follow the interface configs.
    udp_out: VecDeque<(Arc<UdpSocketBg<E>>, TxPacketWithDst)>,
}

/// A TCP socket to poll in the future.
struct PendingTcpConn<E: Ext>(Arc<TcpConnectionBg<E>>);

impl<E: Ext> PartialEq for PendingTcpConn<E> {
    fn eq(&self, other: &Self) -> bool {
        self.0.poll_key() == other.0.poll_key()
    }
}
impl<E: Ext> Eq for PendingTcpConn<E> {}
impl<E: Ext> PartialOrd for PendingTcpConn<E> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<E: Ext> Ord for PendingTcpConn<E> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.0.poll_key().cmp(other.0.poll_key())
    }
}

impl<E: Ext> Borrow<PollKey> for PendingTcpConn<E> {
    fn borrow(&self) -> &PollKey {
        self.0.poll_key()
    }
}

impl<E: Ext> PendingSet<E> {
    fn new() -> Self {
        Self {
            tcp: BTreeSet::new(),
            udp_local: VecDeque::new(),
            udp_out: VecDeque::new(),
        }
    }

    fn update_next_poll_at_ms(
        &mut self,
        socket: &Arc<TcpConnectionBg<E>>,
        poll_at: smoltcp::socket::PollAt,
    ) -> NeedIfacePoll {
        let key = socket.poll_key();
        let old_poll_at_ms = key.next_poll_at_ms.load(Ordering::Relaxed);

        let new_poll_at_ms = match poll_at {
            smoltcp::socket::PollAt::Now => PollKey::IMMEDIATE_VAL,
            smoltcp::socket::PollAt::Time(instant) => instant.total_millis() as u64,
            smoltcp::socket::PollAt::Ingress => PollKey::INACTIVE_VAL,
        };

        // Fast path: There is nothing to update.
        if old_poll_at_ms == new_poll_at_ms {
            return NeedIfacePoll::FALSE;
        }

        // Remove the socket from the pending queue if it is in the queue.
        let owned_socket = if old_poll_at_ms != PollKey::INACTIVE_VAL {
            self.tcp.take(key).unwrap()
        } else {
            PendingTcpConn(socket.clone())
        };

        // Update the poll time _after_ it is removed from the queue.
        key.next_poll_at_ms.store(new_poll_at_ms, Ordering::Relaxed);

        // If no new poll is required, do not add the socket to the pending queue.
        if new_poll_at_ms == PollKey::INACTIVE_VAL {
            return NeedIfacePoll::FALSE;
        }

        // Add the socket back to the queue.
        let inserted = self.tcp.insert(owned_socket);
        debug_assert!(inserted);

        if new_poll_at_ms < old_poll_at_ms {
            NeedIfacePoll::TRUE
        } else {
            NeedIfacePoll::FALSE
        }
    }

    fn pop_tcp_before_now(&mut self, now_at_ms: u64) -> Option<Arc<TcpConnectionBg<E>>> {
        if self.tcp.first().is_some_and(|first| {
            first.0.poll_key().next_poll_at_ms.load(Ordering::Relaxed) <= now_at_ms
        }) {
            self.tcp.pop_first().map(|first| {
                // Reset `next_poll_at_ms` since the socket is no longer in the queue.
                first
                    .0
                    .poll_key()
                    .next_poll_at_ms
                    .store(PollKey::INACTIVE_VAL, Ordering::Relaxed);
                first.0
            })
        } else {
            None
        }
    }

    fn next_poll_at_ms(&self) -> Option<u64> {
        self.tcp
            .first()
            .map(|first| first.0.poll_key().next_poll_at_ms.load(Ordering::Relaxed))
    }
}

/// An extension trait for an interface context.
pub(super) trait IsUnicast {
    /// Returns whether the destination address is a unicast address of an interface.
    ///
    /// For example, if the interface is configured with the address `10.0.2.15/24`, this method
    ///  - will return true for `10.0.2.15` and `10.0.2.254`, and
    ///  - will return false for `10.0.2.255` and `255.255.255.255`.
    ///
    /// Note: This excludes broadcast addresses, link-local broadcast addresses, and multicast
    /// addresses.
    fn is_unicast(&self, dst_addr: smoltcp::wire::IpAddress) -> bool;

    /// Returns whether the destination address is a local unicast address of an interface.
    ///
    /// For example, if the interface is configured with the address `10.0.2.15/24`, this method
    ///  - will return true for `10.0.2.15`, and
    ///  - will return false for `10.0.2.14`, `10.0.2.255`, and `255.255.255.255`.
    ///
    /// Note: "local" means that the IP address belongs to the local interface, not to be confused
    /// with the localhost IP (`127.0.0.1`).
    fn is_unicast_local(&self, dst_addr: smoltcp::wire::IpAddress) -> bool;
}

impl IsUnicast for smoltcp::iface::Context {
    fn is_unicast(&self, dst_addr: smoltcp::wire::IpAddress) -> bool {
        !self.is_broadcast(&dst_addr) && !dst_addr.is_multicast()
    }

    fn is_unicast_local(&self, dst_addr: smoltcp::wire::IpAddress) -> bool {
        use smoltcp::wire::IpAddress;

        match dst_addr {
            IpAddress::Ipv4(dst_addr) => self.ipv4_addr().is_some_and(|addr| {
                // All IPv4 loopback addresses are handled by the same loopback interface.
                // Treating them as local allows direct socket delivery without traversing the
                // device queues.
                addr == dst_addr || (addr.is_loopback() && dst_addr.is_loopback())
            }),
            IpAddress::Ipv6(dst_addr) => self.ipv6_addr().is_some_and(|addr| addr == dst_addr),
        }
    }
}
