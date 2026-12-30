// SPDX-License-Identifier: MPL-2.0

mod addr;
mod common;
mod datagram;
mod ioctl;
pub(crate) mod options;
mod stream;

pub(crate) use addr::IpAddressFamily;
pub(crate) use datagram::DatagramSocket;
pub(in crate::net) use datagram::observer::DatagramObserver;
pub(in crate::net) use stream::observer::StreamObserver;
pub(crate) use stream::{StreamSocket, options as stream_options};

use crate::{
    prelude::*,
    util::net::{Protocol, SockType},
};

/// The INET transport protocol selected by a socket type and protocol pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InetSocketKind {
    Stream,
    Datagram,
}

/// The maximum protocol number defined by Linux (`IPPROTO_MAX` in
/// `include/uapi/linux/in.h`).
const IPPROTO_MAX: i32 = 263;

/// Validates a socket type and protocol pair for the INET address families.
///
/// This mirrors the protocol lookup in Linux's `inet_create()` without
/// allocating a socket: an out-of-range protocol number is `EINVAL`, and a
/// combination that no INET protocol handles is `EPROTONOSUPPORT`.
pub(crate) fn validate_inet_socket(sock_type: SockType, protocol: i32) -> Result<InetSocketKind> {
    if !(0..IPPROTO_MAX).contains(&protocol) {
        return Err(errno!(EINVAL, "the protocol number is out of range"));
    }

    let is_ip_or = |proto: Protocol| protocol == proto as i32;
    match (sock_type, protocol) {
        (SockType::SOCK_STREAM, _)
            if is_ip_or(Protocol::IPPROTO_IP) || is_ip_or(Protocol::IPPROTO_TCP) =>
        {
            Ok(InetSocketKind::Stream)
        }
        (SockType::SOCK_DGRAM, _)
            if is_ip_or(Protocol::IPPROTO_IP) || is_ip_or(Protocol::IPPROTO_UDP) =>
        {
            Ok(InetSocketKind::Datagram)
        }
        _ => Err(errno!(
            EPROTONOSUPPORT,
            "the protocol is not supported by the socket type"
        )),
    }
}
