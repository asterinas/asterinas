// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::file::{
        FileLike,
        file_table::{FdFlags, FileTableInsert},
    },
    net::socket::{
        ip::{DatagramSocket, IpAddressFamily, StreamSocket},
        netlink::{
            NetlinkRouteSocket, NetlinkUeventSocket, StandardNetlinkProtocol, is_valid_protocol,
        },
        unix::{UnixDatagramSocket, UnixStreamSocket},
        vsock::VsockStreamSocket,
    },
    prelude::*,
    util::net::{CSocketAddrFamily, Protocol, SOCK_TYPE_MASK, SockFlags, SockType},
};

pub(super) fn sys_socket(
    domain: i32,
    type_: i32,
    protocol: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let domain = CSocketAddrFamily::try_from(domain)?;
    let sock_type = SockType::try_from(type_ & SOCK_TYPE_MASK)?;
    let raw_type_flags = type_ & !SOCK_TYPE_MASK;
    let allowed_type_flags = (SockFlags::SOCK_CLOEXEC | SockFlags::SOCK_NONBLOCK).bits();
    if raw_type_flags & !allowed_type_flags != 0 {
        return Err(errno!(EINVAL, "unknown socket type flags"));
    }
    let sock_flags = SockFlags::from_bits_truncate(raw_type_flags);
    debug!(
        "domain = {:?}, sock_type = {:?}, sock_flags = {:?}",
        domain, sock_type, sock_flags
    );

    let is_nonblocking = sock_flags.contains(SockFlags::SOCK_NONBLOCK);
    let file_like = match (domain, sock_type) {
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_STREAM) => {
            UnixStreamSocket::new(is_nonblocking, sock_type) as Arc<dyn FileLike>
        }
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_SEQPACKET) => {
            UnixStreamSocket::new(is_nonblocking, sock_type) as Arc<dyn FileLike>
        }
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_RAW | SockType::SOCK_DGRAM) => {
            UnixDatagramSocket::new(is_nonblocking) as Arc<dyn FileLike>
        }
        (CSocketAddrFamily::AF_INET | CSocketAddrFamily::AF_INET6, SockType::SOCK_STREAM) => {
            let protocol = Protocol::try_from(protocol)?;
            debug!("protocol = {:?}", protocol);
            match protocol {
                Protocol::IPPROTO_IP | Protocol::IPPROTO_TCP => {
                    let family = match domain {
                        CSocketAddrFamily::AF_INET => IpAddressFamily::IPv4,
                        CSocketAddrFamily::AF_INET6 => IpAddressFamily::IPv6,
                        _ => unreachable!(),
                    };
                    StreamSocket::new(is_nonblocking, family) as Arc<dyn FileLike>
                }
                _ => return Err(errno!(EAFNOSUPPORT, "unsupported protocol")),
            }
        }
        (CSocketAddrFamily::AF_INET, SockType::SOCK_DGRAM) => {
            let protocol = Protocol::try_from(protocol)?;
            debug!("protocol = {:?}", protocol);
            match protocol {
                Protocol::IPPROTO_IP | Protocol::IPPROTO_UDP => {
                    DatagramSocket::new(is_nonblocking) as Arc<dyn FileLike>
                }
                _ => return Err(errno!(EAFNOSUPPORT, "unsupported protocol")),
            }
        }
        (CSocketAddrFamily::AF_NETLINK, SockType::SOCK_RAW | SockType::SOCK_DGRAM) => {
            let netlink_family = StandardNetlinkProtocol::try_from(protocol as u32);
            debug!("netlink family = {:?}", netlink_family);
            match netlink_family {
                Ok(StandardNetlinkProtocol::ROUTE) => {
                    NetlinkRouteSocket::new(is_nonblocking, sock_type) as Arc<dyn FileLike>
                }
                Ok(StandardNetlinkProtocol::KOBJECT_UEVENT) => {
                    NetlinkUeventSocket::new(is_nonblocking, sock_type) as Arc<dyn FileLike>
                }
                Ok(_) => {
                    return Err(errno!(
                        EAFNOSUPPORT,
                        "some standard netlink families are not supported yet"
                    ));
                }
                Err(_) => {
                    if is_valid_protocol(protocol as u32) {
                        return Err(errno!(
                            EAFNOSUPPORT,
                            "user-provided netlink family is not supported"
                        ));
                    }
                    return Err(errno!(EAFNOSUPPORT, "invalid netlink family"));
                }
            }
        }
        (CSocketAddrFamily::AF_VSOCK, SockType::SOCK_STREAM) => {
            VsockStreamSocket::new(is_nonblocking)? as Arc<dyn FileLike>
        }
        _ => return Err(errno!(EAFNOSUPPORT, "unsupported domain")),
    };

    let fd = {
        let file_table = ctx.thread_local.borrow_file_table();
        let fd_flags = if sock_flags.contains(SockFlags::SOCK_CLOEXEC) {
            FdFlags::CLOEXEC
        } else {
            FdFlags::empty()
        };
        file_table.lock_and_insert(file_like, fd_flags)?
    };

    Ok(SyscallReturn::Return(fd.into()))
}
