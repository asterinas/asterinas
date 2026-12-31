// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::wire::Ipv4Address;

use crate::{
    net::{
        iface::Iface,
        socket::util::{CControlHeader, RecvFlags},
    },
    prelude::*,
    util::net::{CInetAddr, CSocketOptionLevel},
};

/// A control message at the `SOL_IP` level.
#[derive(Debug)]
pub(crate) struct IpControlMessage(Message);

#[derive(Debug)]
enum Message {
    Pktinfo(CInPktinfo),
}

impl IpControlMessage {
    /// Creates an `IP_PKTINFO` message for a packet sent to `dst_addr` and received on `iface`.
    pub(super) fn new_pktinfo(iface: &Iface, dst_addr: Ipv4Address) -> Self {
        // Linux does not report a broadcast address as the local address because it cannot be used
        // as the source address of a reply. Reference:
        // <https://elixir.bootlin.com/linux/v6.15/source/net/ipv4/fib_frontend.c#L269-L309>.
        let local_addr = match iface.ipv4_cidr() {
            Some(cidr) if cidr.broadcast() == Some(dst_addr) => cidr.address(),
            _ => dst_addr,
        };

        Self(Message::Pktinfo(CInPktinfo {
            ipi_ifindex: iface.index().cast_signed(),
            ipi_spec_dst: local_addr.into(),
            ipi_addr: dst_addr.into(),
        }))
    }

    pub(crate) fn write_to(&self, writer: &mut VmWriter) -> Result<(CControlHeader, RecvFlags)> {
        match &self.0 {
            Message::Pktinfo(pktinfo) => pktinfo.write_to(writer),
        }
    }
}

/// `in_pktinfo` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.15/source/include/uapi/linux/in.h#L250>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct CInPktinfo {
    /// Index of the interface on which the packet was received.
    ipi_ifindex: i32,
    /// Local address of the packet.
    ipi_spec_dst: CInetAddr,
    /// Destination address in the packet header.
    ipi_addr: CInetAddr,
}

impl CInPktinfo {
    fn write_to(&self, writer: &mut VmWriter) -> Result<(CControlHeader, RecvFlags)> {
        let payload_len =
            size_of::<Self>().min(CControlHeader::payload_len_from_total(writer.avail())?);
        let output_flags = if payload_len != size_of::<Self>() {
            RecvFlags::MSG_CTRUNC
        } else {
            RecvFlags::empty()
        };

        let header = CControlHeader::new(
            CSocketOptionLevel::SOL_IP,
            CIpControlType::IP_PKTINFO as i32,
            payload_len,
        );
        writer.write_val(&header)?;
        writer.write_fallible(&mut VmReader::from(self.as_bytes()))?;

        Ok((header, output_flags))
    }
}

/// Control message types at the `SOL_IP` level.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.15/source/include/uapi/linux/in.h#L108>.
#[expect(non_camel_case_types)]
#[repr(i32)]
#[derive(Clone, Copy, Debug)]
enum CIpControlType {
    IP_PKTINFO = 8,
}
