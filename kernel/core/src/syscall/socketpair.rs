// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::file::{
        FileLike,
        file_table::{FdFlags, FileTableInsert, RawFileDesc},
    },
    net::socket::unix::{UnixDatagramSocket, UnixStreamSocket},
    prelude::*,
    util::net::{CSocketAddrFamily, Protocol, SOCK_TYPE_MASK, SockFlags, SockType},
};

pub(super) fn sys_socketpair(
    domain: i32,
    type_: i32,
    protocol: i32,
    sv: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let domain = CSocketAddrFamily::try_from(domain)?;
    let sock_type = SockType::try_from(type_ & SOCK_TYPE_MASK)?;
    let sock_flags = SockFlags::from_bits_truncate(type_ & !SOCK_TYPE_MASK);
    let protocol = Protocol::try_from(protocol)?;
    debug!(
        "domain = {:?}, sock_type = {:?}, sock_flags = {:?}, protocol = {:?}",
        domain, sock_type, sock_flags, protocol
    );

    macro_rules! file_pair {
        ($expr:expr) => {{
            let (socket_a, socket_b) = $expr;
            (socket_a as Arc<dyn FileLike>, socket_b as Arc<dyn FileLike>)
        }};
    }

    let nonblocking = sock_flags.contains(SockFlags::SOCK_NONBLOCK);
    let (socket_a, socket_b) = match (domain, sock_type) {
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_STREAM) => {
            file_pair!(UnixStreamSocket::new_pair(nonblocking, sock_type))
        }
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_SEQPACKET) => {
            file_pair!(UnixStreamSocket::new_pair(nonblocking, sock_type))
        }
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_RAW | SockType::SOCK_DGRAM) => {
            file_pair!(UnixDatagramSocket::new_pair(nonblocking))
        }
        // The INET families do not support `socketpair()`.  As on Linux, the
        // protocol and socket type are validated first, so an unsupported
        // combination is `EPROTONOSUPPORT` and a supported one is `EOPNOTSUPP`.
        (CSocketAddrFamily::AF_INET | CSocketAddrFamily::AF_INET6, SockType::SOCK_STREAM) => {
            match protocol {
                Protocol::IPPROTO_IP | Protocol::IPPROTO_TCP => {
                    return Err(errno!(
                        EOPNOTSUPP,
                        "creating a socket pair is not supported for stream sockets"
                    ));
                }
                _ => {
                    return Err(errno!(
                        EPROTONOSUPPORT,
                        "the protocol is not supported by stream sockets"
                    ));
                }
            }
        }
        (CSocketAddrFamily::AF_INET, SockType::SOCK_DGRAM) => match protocol {
            Protocol::IPPROTO_IP | Protocol::IPPROTO_UDP => {
                return Err(errno!(
                    EOPNOTSUPP,
                    "creating a socket pair is not supported for datagram sockets"
                ));
            }
            _ => {
                return Err(errno!(
                    EPROTONOSUPPORT,
                    "the protocol is not supported by datagram sockets"
                ));
            }
        },
        // The address family is supported, but this socket type is not.
        (CSocketAddrFamily::AF_INET | CSocketAddrFamily::AF_INET6, _) => {
            return Err(errno!(
                EPROTONOSUPPORT,
                "the socket type is not supported by the protocol family"
            ));
        }
        _ => {
            return Err(errno!(
                EAFNOSUPPORT,
                "creating a socket pair for this family is not supported"
            ));
        }
    };

    let socket_fds = {
        let file_table = ctx.thread_local.borrow_file_table();
        let fd_flags = if sock_flags.contains(SockFlags::SOCK_CLOEXEC) {
            FdFlags::CLOEXEC
        } else {
            FdFlags::empty()
        };
        let [fd_a, fd_b] = file_table.lock_and_insert_multiple([socket_a, socket_b], fd_flags)?;
        SocketFds(fd_a.into(), fd_b.into())
    };
    ctx.user_space().write_val(sv, &socket_fds)?;

    Ok(SyscallReturn::Return(0))
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct SocketFds(RawFileDesc, RawFileDesc);
