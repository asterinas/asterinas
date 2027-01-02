// SPDX-License-Identifier: MPL-2.0

use alloc::{sync::Arc, vec::Vec};

use smoltcp::{
    iface::Route,
    wire::{EthernetAddress, Ipv4Address, Ipv4Cidr, Ipv6Cidr},
};

use super::{
    BindPortConfig, BoundTcpPort, BoundUdpPort, InterfaceFlags, InterfaceName, InterfaceType,
};
use crate::{errors::BindError, ext::Ext};

/// A network interface.
///
/// A network interface (abbreviated as iface) is a hardware or software component that connects a
/// computer to a network. Network interfaces can be physical components like Ethernet ports or
/// wireless adapters. They can also be virtual interfaces created by software, such as virtual
/// private network (VPN) connections.
pub trait Iface<E>: internal::IfaceInternal<E> + Send + Sync {
    /// Returns the Ethernet address, if the interface uses Ethernet framing.
    fn ethernet_addr(&self) -> Option<EthernetAddress>;

    /// Transmits or receives packets queued in the iface, and updates socket status accordingly.
    fn poll(&self);

    /// Returns the maximum transmission unit.
    fn mtu(&self) -> usize;
}

impl<E: Ext> dyn Iface<E> {
    // FIXME: The reason for binding the socket and the iface together is because there are
    // limitations inside smoltcp. See discussion at
    // <https://github.com/smoltcp-rs/smoltcp/issues/779>.

    /// Binds a TCP port to the iface.
    ///
    /// If no specific port is given in [`BindPortConfig`], the iface will pick up an ephemeral
    /// port.
    pub fn bind_tcp(
        self: &Arc<Self>,
        config: BindPortConfig,
    ) -> Result<BoundTcpPort<E>, BindError> {
        let common = self.common();
        common.bind_tcp(self.clone(), config)
    }

    /// Binds a UDP port to the iface.
    ///
    /// If no specific port is given in [`BindPortConfig`], the iface will pick up an ephemeral
    /// port.
    pub fn bind_udp(
        self: &Arc<Self>,
        config: BindPortConfig,
    ) -> Result<BoundUdpPort<E>, BindError> {
        let common = self.common();
        common.bind_udp(self.clone(), config)
    }

    /// Returns the interface index.
    pub fn index(&self) -> u32 {
        self.common().index()
    }

    /// Gets the name of the iface.
    ///
    /// In Linux, the name is usually the driver name followed by a unit number.
    pub fn name(&self) -> &InterfaceName {
        self.common().name()
    }

    /// Returns the interface type.
    pub fn type_(&self) -> InterfaceType {
        self.common().type_()
    }

    /// Returns the interface flags.
    pub fn flags(&self) -> InterfaceFlags {
        self.common().flags()
    }

    // FIXME: Linux and smoltcp allow multiple IP CIDRs per interface, while the
    // address-related APIs below only account for the first CIDR of each family.

    /// Gets the IPv4 CIDR of the iface, if any.
    pub fn ipv4_cidr(&self) -> Option<Ipv4Cidr> {
        self.common().ipv4_cidr()
    }

    /// Gets the IPv6 CIDR of the iface, if any.
    pub fn ipv6_cidr(&self) -> Option<Ipv6Cidr> {
        self.common().ipv6_cidr()
    }

    /// Replaces the IPv4 CIDR of the iface.
    ///
    /// Returns `false` if the new CIDR could not be installed (e.g. the smoltcp
    /// address list is full). See the FIXME above about the single-CIDR model.
    pub fn set_ipv4_cidr(&self, cidr: Ipv4Cidr) -> bool {
        self.common().set_ipv4_cidr(cidr)
    }

    /// Gets the IPv4 broadcast address of the iface, if any.
    ///
    /// IPv6 does not define broadcast addresses and uses multicast instead.
    pub fn broadcast_addr(&self) -> Option<Ipv4Address> {
        self.common().ipv4_cidr()?.broadcast()
    }

    /// Returns routes currently installed in the interface.
    pub fn routes(&self) -> Vec<Route> {
        self.common().routes()
    }

    /// Returns a reference to the associated [`ScheduleNextPoll`].
    ///
    /// [`ScheduleNextPoll`]: crate::iface::sched::ScheduleNextPoll
    pub fn sched_poll(&self) -> &E::ScheduleNextPoll {
        self.common().sched_poll()
    }
}

pub(super) mod internal {
    use smoltcp::wire::IpAddress;

    use crate::{ext::Ext, iface::common::IfaceCommon, packet::FreshTxPacket};

    /// An internal trait that abstracts the common part of different ifaces.
    pub trait IfaceInternal<E> {
        fn common(&self) -> &IfaceCommon<E>
        where
            E: Ext;

        /// Allocates a packet buffer for transmission through this iface to the specified
        /// destination address.
        ///
        /// This differs from [`AnyNetworkDevice::alloc_tx_buffer`] in that, if the address is local
        /// (i.e., the interface address itself), the buffer is allocated directly, bypassing the
        /// device-specific allocator and preventing secrets from being leaked to DMA-mapped memory.
        ///
        /// [`AnyNetworkDevice::alloc_tx_buffer`]: crate::device::AnyNetworkDevice::alloc_tx_buffer
        fn alloc_buffer_to_dst(
            &self,
            dst_addr: IpAddress,
            payload_len: usize,
        ) -> Result<FreshTxPacket, ostd::Error>;
    }
}
