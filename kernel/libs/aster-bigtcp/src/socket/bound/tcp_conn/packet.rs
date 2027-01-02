// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmReader;
use smoltcp::wire::{IpRepr, TcpRepr};

use crate::{
    iface::PacketSlice,
    packet::{ApplicationLayer, FreshTxPacket, RxPacket},
};

/// A TCP packet with an owned or borrowed payload.
pub(crate) enum TcpPacket<'a> {
    Owned(OwnedTcpPacket),
    Local(&'a IpRepr, &'a TcpRepr<'a>),
}

impl TcpPacket<'_> {
    pub(crate) fn headers(&self) -> (&IpRepr, &TcpRepr<'_>) {
        match self {
            Self::Owned(packet) => (&packet.ip, &packet.tcp),
            Self::Local(ip, tcp) => (ip, tcp),
        }
    }

    pub(crate) fn payload(&self) -> PacketSlice<'_> {
        match self {
            Self::Owned(packet) => packet.payload.reader().into(),
            Self::Local(_, tcp) => tcp.payload.into(),
        }
    }

    /// Returns an owned packet, copying the payload only for local delivery.
    pub(crate) fn into_owned(self) -> Option<OwnedTcpPacket> {
        let (ip, tcp) = match self {
            Self::Owned(packet) => return Some(packet),
            Self::Local(ip, tcp) => (ip, tcp),
        };

        let bytes = tcp.payload;
        // `to_rx_packet` can reuse the allocation only if it has no TX DMA mapping.
        let mut builder = FreshTxPacket::<ApplicationLayer>::alloc(bytes.len())
            .ok()?
            .to_builder();

        let written_len = builder.append_writer().write(&mut VmReader::from(bytes));
        debug_assert_eq!(written_len, bytes.len());
        builder.commit(written_len);

        Some(OwnedTcpPacket {
            ip: ip.clone(),
            tcp: TcpRepr {
                payload: &[],
                ..*tcp
            },
            payload: builder.build().to_rx_packet()?,
        })
    }
}

/// A TCP packet with an owned payload ([`RxPacket`]).
pub(crate) struct OwnedTcpPacket {
    pub ip: IpRepr,
    pub tcp: TcpRepr<'static>,
    pub payload: RxPacket<ApplicationLayer>,
}

impl OwnedTcpPacket {
    pub(super) fn memory_usage(&self) -> usize {
        size_of::<Self>() + self.payload.memory_usage()
    }
}
