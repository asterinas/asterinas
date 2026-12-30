// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::wire::IpEndpoint;
use bound::BoundDatagram;
use unbound::{BindOptions, UnboundDatagram};

use super::{
    addr::{IpAddressFamily, UNSPECIFIED_LOCAL_ENDPOINT},
    ioctl::ipv4_ioctl,
};
use crate::{
    events::IoEvents,
    fs::file::FileCommon,
    net::{
        route::is_broadcast_endpoint,
        socket::{
            Socket,
            ip::{
                common::map_unspecified_to_localhost,
                options::{IpOptionSet, SetIpLevelOption},
            },
            new_socket_common,
            options::{Error as SocketError, SocketOption, macros::sock_option_mut},
            private::SocketPrivate,
            util::{
                MessageHeader, RecvFlags, RecvOutput, SendFlags, SocketAddr,
                datagram_common::{Inner, select_remote_and_bind_mut},
                options::{
                    GetSocketLevelOption, SetSocketLevelOption, SocketOptionSet, SocketTimeouts,
                },
            },
        },
    },
    prelude::*,
    process::signal::{PollHandle, Pollable, Pollee},
    util::{MultiRead, MultiWrite, ioctl::RawIoctl, net::SockType},
};

mod bound;
pub(super) mod observer;
mod unbound;

pub(crate) struct DatagramSocket {
    // Lock order: `inner` first, `options` second
    inner: Mutex<Inner<UnboundDatagram, BoundDatagram>>,
    options: RwLock<OptionSet>,
    timeouts: SocketTimeouts,

    pollee: Pollee,
    common: FileCommon,
}

#[derive(Clone, Debug)]
struct OptionSet {
    socket: SocketOptionSet,
    ip: IpOptionSet,
    // TODO: UDP option set
}

impl OptionSet {
    fn new() -> Self {
        let socket = SocketOptionSet::new_udp();
        let ip = IpOptionSet::new_udp();
        OptionSet { socket, ip }
    }
}

impl DatagramSocket {
    pub(crate) fn new(is_nonblocking: bool) -> Arc<Self> {
        let unbound_datagram = UnboundDatagram::new();
        Arc::new(Self {
            inner: Mutex::new(Inner::Unbound(unbound_datagram)),
            options: RwLock::new(OptionSet::new()),
            timeouts: SocketTimeouts::new(),
            pollee: Pollee::new(),
            common: new_socket_common(is_nonblocking),
        })
    }

    fn try_recv(
        &self,
        writer: &mut dyn MultiWrite,
        flags: RecvFlags,
    ) -> Result<(RecvOutput, SocketAddr)> {
        let result = {
            let mut inner = self.inner.lock();
            let Inner::Bound(bound_datagram) = &mut *inner else {
                return Err(errno!(EAGAIN, "the socket is not bound"));
            };

            bound_datagram
                .try_recv(writer, flags)
                .map(|(output, remote_endpoint)| (output, remote_endpoint.into()))?
        };

        self.pollee.invalidate();

        Ok(result)
    }

    fn try_send(
        &self,
        reader: &mut dyn MultiRead,
        remote: Option<&IpEndpoint>,
        flags: SendFlags,
    ) -> Result<usize> {
        let (sent_bytes, iface_to_poll) = select_remote_and_bind_mut(
            &mut *self.inner.lock(),
            remote,
            |inner| {
                let remote_endpoint = remote.ok_or_else(|| {
                    errno!(EDESTADDRREQ, "the destination address is not specified",)
                })?;
                inner.bind_ephemeral(remote_endpoint, &self.pollee)
            },
            |bound_datagram, remote_endpoint| {
                let sent_bytes = bound_datagram.try_send(reader, remote_endpoint, flags)?;
                let iface_to_poll = bound_datagram.iface().clone();
                Ok((sent_bytes, iface_to_poll))
            },
        )?;

        self.pollee.invalidate();
        iface_to_poll.poll();

        Ok(sent_bytes)
    }
}

impl Pollable for DatagramSocket {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents {
        self.pollee
            .poll_with(mask, poller, || self.inner.lock().check_io_events())
    }
}

impl SocketPrivate for DatagramSocket {
    fn is_nonblocking(&self) -> bool {
        self.common.is_nonblocking()
    }

    fn protocol_ioctl(&self, raw_ioctl: RawIoctl) -> Result<i32> {
        // Handle common IPv4/IPv6 ioctl commands.
        // TODO: Handle IPv6 ioctls once UDP sockets support IPv6.
        ipv4_ioctl(raw_ioctl)

        // Handle ioctl commands that require UDP-specific handling.
    }
}

impl Socket for DatagramSocket {
    fn bind(&self, socket_addr: SocketAddr) -> Result<()> {
        let endpoint = try_into_ipv4_endpoint(socket_addr)?;
        let can_reuse = self.options.read().socket.reuse_addr();

        self.inner
            .lock()
            .bind(&endpoint, &self.pollee, BindOptions { can_reuse })
    }

    fn connect(&self, socket_addr: SocketAddr) -> Result<()> {
        let endpoint = map_unspecified_to_localhost(try_into_ipv4_endpoint(socket_addr)?);
        let can_broadcast = self.options.read().socket.broadcast();
        if !can_broadcast && is_broadcast_endpoint(&endpoint) {
            return Err(errno!(
                EACCES,
                "connecting to a broadcast address without SO_BROADCAST is not allowed"
            ));
        }

        self.inner.lock().connect(&endpoint, &self.pollee)
    }

    fn addr(&self) -> Result<SocketAddr> {
        let endpoint = self
            .inner
            .lock()
            .addr()
            .unwrap_or(UNSPECIFIED_LOCAL_ENDPOINT);

        Ok(endpoint.into())
    }

    fn peer_addr(&self) -> Result<SocketAddr> {
        let endpoint = *self
            .inner
            .lock()
            .peer_addr()
            .ok_or_else(|| errno!(ENOTCONN, "the socket is not connected"))?;

        Ok(endpoint.into())
    }

    fn sendmsg(
        &self,
        reader: &mut dyn MultiRead,
        message_header: MessageHeader,
        flags: SendFlags,
    ) -> Result<usize> {
        // TODO: Deal with flags
        if !flags.is_all_supported() {
            warn!("unsupported flags: {:?}", flags);
        }

        let MessageHeader {
            addr,
            control_messages,
        } = message_header;

        let endpoint = addr.map(try_into_ipv4_endpoint).transpose()?;

        if let Some(endpoint) = endpoint.as_ref() {
            let can_broadcast = self.options.read().socket.broadcast();
            if !can_broadcast && is_broadcast_endpoint(endpoint) {
                return Err(errno!(
                    EACCES,
                    "sending to a broadcast address without SO_BROADCAST is not allowed"
                ));
            }
        }

        if !control_messages.is_empty() {
            // TODO: Support sending control message
            warn!("sending control message is not supported");
        }

        self.block_on(IoEvents::OUT, self.timeouts.send_timeout(), || {
            self.try_send(reader, endpoint.as_ref(), flags)
        })
    }

    fn recvmsg(
        &self,
        writer: &mut dyn MultiWrite,
        flags: RecvFlags,
    ) -> Result<(RecvOutput, MessageHeader)> {
        // TODO: Deal with flags
        if !flags.is_all_supported() {
            warn!("unsupported flags: {:?}", flags);
        }

        let (output, peer_addr) =
            self.block_on(IoEvents::IN, self.timeouts.recv_timeout(), || {
                self.try_recv(writer, flags)
            })?;

        // TODO: Receive control message

        let message_header = MessageHeader::new(Some(peer_addr), Vec::new());

        Ok((output, message_header))
    }

    fn get_option(&self, option: &mut dyn SocketOption) -> Result<()> {
        sock_option_mut!(match option {
            socket_errors @ SocketError => {
                // TODO: Support socket errors for UDP sockets
                socket_errors.set(None);
                return Ok(());
            }
            _ => (),
        });

        let inner = self.inner.lock();
        let options = self.options.read();

        // Deal with socket-level options
        match options
            .socket
            .get_option(option, &(&*inner, &self.timeouts))
        {
            Err(err) if err.error() == Errno::ENOPROTOOPT => (),
            res => return res,
        }

        // Deal with IP-level options
        options.ip.get_option(option)
    }

    fn set_option(&self, option: &dyn SocketOption) -> Result<()> {
        let inner = self.inner.lock();
        let mut options = self.options.write();

        // Deal with socket-level options
        let need_iface_poll = match options
            .socket
            .set_option(option, &(&*inner, &self.timeouts))
        {
            Err(err) if err.error() == Errno::ENOPROTOOPT => {
                // Deal with IP-level options
                options.ip.set_option(option, &*inner)?
            }
            Err(err) => return Err(err),
            Ok(need_iface_poll) => need_iface_poll,
        };

        let iface_to_poll = need_iface_poll
            .then(|| match &*inner {
                Inner::Unbound(_) => None,
                Inner::Bound(bound_datagram) => Some(bound_datagram.iface().clone()),
            })
            .flatten();

        drop(inner);
        drop(options);

        if let Some(iface) = iface_to_poll {
            iface.poll();
        }

        Ok(())
    }

    fn common(&self) -> &FileCommon {
        &self.common
    }
}

impl GetSocketLevelOption for (&Inner<UnboundDatagram, BoundDatagram>, &SocketTimeouts) {
    fn socket_type(&self) -> SockType {
        SockType::SOCK_DGRAM
    }

    fn socket_protocol(&self) -> Option<i32> {
        Some(crate::util::net::Protocol::IPPROTO_UDP as i32)
    }

    fn is_listening(&self) -> bool {
        false
    }

    fn socket_timeouts(&self) -> Option<&SocketTimeouts> {
        Some(self.1)
    }
}

impl SetSocketLevelOption for (&Inner<UnboundDatagram, BoundDatagram>, &SocketTimeouts) {
    fn set_reuse_addr(&self, reuse_addr: bool) {
        let Inner::Bound(bound) = self.0 else {
            return;
        };

        bound.bound_port().set_can_reuse(reuse_addr);
    }

    fn socket_timeouts(&self) -> Option<&SocketTimeouts> {
        Some(self.1)
    }
}

impl SetIpLevelOption for Inner<UnboundDatagram, BoundDatagram> {
    fn set_hdrincl(&self, _hdrincl: bool) -> Result<()> {
        Err(errno!(
            ENOPROTOOPT,
            "IP_HDRINCL cannot be set on UDP sockets"
        ))
    }
}

fn try_into_ipv4_endpoint(socket_addr: SocketAddr) -> Result<IpEndpoint> {
    let endpoint: IpEndpoint = socket_addr.try_into()?;
    // `DatagramSocket` currently supports only `AF_INET`.
    if IpAddressFamily::from(endpoint.addr) != IpAddressFamily::IPv4 {
        return Err(errno!(
            EAFNOSUPPORT,
            "the protocol family does not match the address family"
        ));
    }
    Ok(endpoint)
}

#[cfg(ktest)]
mod test {
    use core::net::{Ipv4Addr, Ipv6Addr};

    use ostd::prelude::ktest;

    use super::*;

    fn send_to(socket: &DatagramSocket, addr: SocketAddr) -> Result<usize> {
        let payload = [0u8; 4];
        let mut reader = VmReader::from(payload.as_slice()).to_fallible();
        let header = MessageHeader::new(Some(addr), Vec::new());
        socket.sendmsg(&mut reader, header, SendFlags::empty())
    }

    #[ktest]
    fn rejects_ipv6_addresses() {
        crate::time::clocks::init_for_ktest();

        let socket = DatagramSocket::new(true);

        let err = socket
            .bind(SocketAddr::IPv6(Ipv6Addr::LOCALHOST, 20001))
            .unwrap_err();
        assert_eq!(err.error(), Errno::EAFNOSUPPORT);

        let err = socket
            .connect(SocketAddr::IPv6(Ipv6Addr::LOCALHOST, 20001))
            .unwrap_err();
        assert_eq!(err.error(), Errno::EAFNOSUPPORT);

        let err = send_to(
            &socket,
            SocketAddr::IPv6(Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 20004),
        )
        .unwrap_err();
        assert_eq!(err.error(), Errno::EAFNOSUPPORT);

        let err = send_to(
            &socket,
            SocketAddr::IPv6(Ipv4Addr::new(172, 20, 20, 170).to_ipv6_mapped(), 20001),
        )
        .unwrap_err();
        assert_eq!(err.error(), Errno::EAFNOSUPPORT);

        let err = send_to(&socket, SocketAddr::IPv6(Ipv6Addr::UNSPECIFIED, 20000)).unwrap_err();
        assert_eq!(err.error(), Errno::EAFNOSUPPORT);
    }
}
