// SPDX-License-Identifier: MPL-2.0

//! Handle address-related requests.

use alloc::borrow::ToOwned;
use core::{
    net::{IpAddr, Ipv4Addr},
    num::NonZeroU32,
};

use aster_bigtcp::{
    iface::InterfaceFlags,
    wire::{IpCidr, Ipv4Cidr},
};

use super::util::{self, ResponseMode};
use crate::{
    net::{
        iface::{Iface, iter_all_ifaces},
        socket::netlink::{
            message::{CMsgSegHdr, CSegmentType, ErrorSegment, GetRequestFlags, SegHdrCommonFlags},
            route::message::{
                AddrAttr, AddrAttrClass, AddrMessageFlags, AddrProtocol, AddrSegment, CIfaddrMsg,
                RtScope, RtnlSegment,
            },
        },
    },
    prelude::*,
    util::net::CSocketAddrFamily,
};

pub(super) fn do_get_addr(
    request_segment: &AddrSegment,
    strict_check: bool,
) -> Result<Vec<RtnlSegment>> {
    let dump_all = {
        let flags = GetRequestFlags::from_bits_truncate(request_segment.header().flags);
        flags.contains(GetRequestFlags::DUMP)
    };
    if !dump_all {
        return Err(errno!(EOPNOTSUPP, "GETADDR only supports dump requests"));
    }

    validate_getaddr_request(request_segment, strict_check)?;

    let requested_family = request_segment.body().family;
    // Linux filters address dumps by a nonzero interface index only in strict mode.
    // References:
    // - <https://elixir.bootlin.com/linux/v7.1/source/net/ipv4/devinet.c#L1950>
    // - <https://elixir.bootlin.com/linux/v7.1/source/net/ipv6/addrconf.c#L5430>
    let requested_index = strict_check
        .then(|| NonZeroU32::new(request_segment.body().index))
        .flatten();
    let mut ifaces = iter_all_ifaces()
        .filter(|iface| requested_index.is_none_or(|index| index.get() == iface.index()))
        .peekable();
    if requested_index.is_some() && ifaces.peek().is_none() {
        return Err(errno!(ENODEV, "the interface does not exist"));
    }

    let mut addr_segments: Vec<AddrSegment> = ifaces
        .flat_map(|iface| iface_to_new_addrs(request_segment.header(), requested_family, iface))
        .collect();

    // Linux dumps IPv4 addresses before IPv6 addresses
    // while preserving interface order within each family.
    addr_segments.sort_by_key(|segment| segment.body().family);

    let mut response_segments: Vec<RtnlSegment> = addr_segments
        .into_iter()
        .map(RtnlSegment::NewAddr)
        .collect();

    let response_mode = if requested_index.is_some() {
        ResponseMode::FilteredDump
    } else {
        ResponseMode::Dump
    };
    util::finish_response(
        request_segment.header(),
        response_mode,
        &mut response_segments,
    );

    Ok(response_segments)
}

/// Handles a `RTM_NEWADDR` request for an IPv4 address.
///
/// Linux semantics implemented here (subset):
/// - the address comes from `IFA_LOCAL`, falling back to `IFA_ADDRESS`;
/// - `NLM_F_EXCL` with an already-existing address fails with `EEXIST`;
/// - on success the reply is an ACK (`NLMSG_ERROR` with error 0), as Linux sends
///   for NEWADDR when the request includes the ACK flag (busybox/ip always does).
///
/// Limitations (documented, not hidden):
/// - IPv4 only; IPv6 addresses fail with `EAFNOSUPPORT`.
/// - The iface model keeps a single IPv4 CIDR (see the FIXME in aster-bigtcp), so
///   adding an address replaces the previous IPv4 CIDR instead of appending.
pub(super) fn do_new_addr(request_segment: &AddrSegment) -> Result<Vec<RtnlSegment>> {
    let body = request_segment.body();
    let header = request_segment.header();

    if body.family == CSocketAddrFamily::AF_INET6 as u8 {
        return Err(errno!(EAFNOSUPPORT, "only IPv4 addresses are supported"));
    }
    if body.family != CSocketAddrFamily::AF_INET as u8
        && body.family != CSocketAddrFamily::AF_UNSPEC as u8
    {
        return Err(errno!(EAFNOSUPPORT, "unsupported address family"));
    }
    if body.prefix_len > 32 {
        return Err(errno!(EINVAL, "invalid IPv4 prefix length"));
    }

    let mut local_ipv4: Option<Ipv4Addr> = None;
    let mut address_ipv4: Option<Ipv4Addr> = None;
    let mut label: Option<CString> = None;
    for attr in request_segment.attrs() {
        match attr {
            AddrAttr::Local(IpAddr::V4(addr)) => local_ipv4 = Some(*addr),
            AddrAttr::Address(IpAddr::V4(addr)) => address_ipv4 = Some(*addr),
            AddrAttr::Local(_) | AddrAttr::Address(_) => {
                return Err(errno!(EAFNOSUPPORT, "only IPv4 addresses are supported"));
            }
            AddrAttr::Label(name) => label = Some(name.clone()),
            _ => {}
        }
    }
    let address = local_ipv4
        .or(address_ipv4)
        .ok_or_else(|| errno!(EINVAL, "NEWADDR without a local IPv4 address"))?;

    let iface = iter_all_ifaces()
        .find(|iface| {
            if body.index != 0 {
                iface.index() == body.index
            } else if let Some(label) = &label {
                iface.name().as_cstr() == label.as_c_str()
            } else {
                false
            }
        })
        .ok_or_else(|| errno!(ENODEV, "the interface does not exist"))?;

    let prefix_len = if body.prefix_len == 0 {
        32
    } else {
        body.prefix_len
    };
    let octets = address.octets();
    let cidr = Ipv4Cidr::new(
        aster_bigtcp::wire::Ipv4Address::new(octets[0], octets[1], octets[2], octets[3]),
        prefix_len,
    );

    const NLM_F_EXCL: u16 = 0x0200;
    if iface.ipv4_cidr() == Some(cidr) {
        if header.flags & NLM_F_EXCL != 0 {
            return Err(errno!(EEXIST, "address already exists"));
        }
        return Ok(ack_new_addr(header));
    }

    if !iface.set_ipv4_cidr(cidr) {
        return Err(errno!(ENOSPC, "could not install the IPv4 CIDR"));
    }
    Ok(ack_new_addr(header))
}

fn ack_new_addr(request_header: &CMsgSegHdr) -> Vec<RtnlSegment> {
    vec![RtnlSegment::Error(ErrorSegment::new_from_request(
        request_header,
        None,
    ))]
}

fn validate_getaddr_request(request_segment: &AddrSegment, strict_check: bool) -> Result<()> {
    if !strict_check {
        return Ok(());
    }

    let body = request_segment.body();
    // These fields are reserved in GETADDR dumps.
    // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/ipv4/devinet.c#L1800>.
    if body.prefix_len != 0 || body.flags != 0 || body.scope != 0 {
        return Err(errno!(
            EINVAL,
            "the address request header contains nonzero prefix length, flags, or scope"
        ));
    }

    // Linux permits only `IFA_TARGET_NETNSID` in strict address dumps.
    // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/ipv4/devinet.c#L1811>.
    const ALLOWED: AddrAttrClass = AddrAttrClass::TARGET_NETNSID;
    if request_segment
        .attrs()
        .iter()
        .any(|attr| attr.class() != ALLOWED)
    {
        return Err(errno!(
            EINVAL,
            "the attribute is not allowed in an address dump request"
        ));
    }
    Ok(())
}

fn iface_to_new_addrs(
    request_header: &CMsgSegHdr,
    requested_family: u8,
    iface: &Arc<Iface>,
) -> impl IntoIterator<Item = AddrSegment> {
    let mut addr_segments = [None, None];

    // Linux dumps addresses for all families
    // when the requested family is neither AF_INET nor AF_INET6.
    let dump_ipv4 = requested_family != CSocketAddrFamily::AF_INET6 as u8;
    let dump_ipv6 = requested_family != CSocketAddrFamily::AF_INET as u8;

    if dump_ipv4 && let Some(cidr) = iface.ipv4_cidr() {
        addr_segments[0] = Some(iface_to_new_addr(request_header, iface, IpCidr::Ipv4(cidr)));
    };

    if dump_ipv6 && let Some(cidr) = iface.ipv6_cidr() {
        addr_segments[1] = Some(iface_to_new_addr(request_header, iface, IpCidr::Ipv6(cidr)));
    }

    addr_segments.into_iter().flatten()
}

fn iface_to_new_addr(
    request_header: &CMsgSegHdr,
    iface: &Arc<Iface>,
    ip_cidr: IpCidr,
) -> AddrSegment {
    let (family, address, prefix_len, scope) = match ip_cidr {
        IpCidr::Ipv4(ipv4_cidr) => {
            let ipv4_addr = ipv4_cidr.address();
            let scope = if ipv4_addr.is_loopback() {
                RtScope::HOST
            } else {
                RtScope::UNIVERSE
            };
            (
                CSocketAddrFamily::AF_INET,
                ipv4_addr.into(),
                ipv4_cidr.prefix_len(),
                scope,
            )
        }
        IpCidr::Ipv6(ipv6_cidr) => {
            let ipv6_addr = ipv6_cidr.address();
            let scope = if ipv6_addr.is_loopback() {
                RtScope::HOST
            } else if ipv6_addr.is_unicast_link_local() {
                RtScope::LINK
            } else {
                RtScope::UNIVERSE
            };
            (
                CSocketAddrFamily::AF_INET6,
                ipv6_addr.into(),
                ipv6_cidr.prefix_len(),
                scope,
            )
        }
    };

    let header = CMsgSegHdr {
        len: 0,
        type_: CSegmentType::NEWADDR as _,
        flags: SegHdrCommonFlags::empty().bits(),
        seq: request_header.seq,
        pid: request_header.pid,
    };

    let flags = AddrMessageFlags::PERMANENT;
    let addr_message = CIfaddrMsg {
        family: family as _,
        prefix_len,
        flags: flags.bits() as u8,
        scope: scope as u8,
        index: iface.index(),
    };

    let attrs = match address {
        IpAddr::V4(_) => {
            // Linux may report the following IPv4 address attributes, in order:
            // `IFA_ADDRESS`, `IFA_LOCAL`, `IFA_BROADCAST`, `IFA_LABEL`, `IFA_PROTO`,
            // `IFA_FLAGS`, `IFA_RT_PRIORITY`, and `IFA_CACHEINFO`.
            // TODO: Support `IFA_PROTO`, `IFA_RT_PRIORITY`, and `IFA_CACHEINFO`.
            // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/ipv4/devinet.c#L1759>.
            let mut attrs = vec![
                // On a point-to-point link, `IFA_ADDRESS` is the peer address.
                // Otherwise, it equals `IFA_LOCAL`.
                // Since `Iface` does not support peer addresses,
                // report the local address here.
                // Reference: <https://elixir.bootlin.com/linux/v7.1/source/include/uapi/linux/if_addr.h#L16>.
                AddrAttr::Address(address),
                AddrAttr::Local(address),
            ];
            if iface.flags().contains(InterfaceFlags::BROADCAST)
                && let Some(broadcast_address) = iface.broadcast_addr()
            {
                attrs.push(AddrAttr::Broadcast(broadcast_address));
            }
            attrs.extend([
                // Linux defaults `IFA_LABEL` to the interface name
                // when no per-address label is configured.
                // Since `Iface` does not support per-address labels,
                // report the interface name.
                // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/ipv4/devinet.c#L1765>.
                AddrAttr::Label(iface.name().as_cstr().to_owned()),
                AddrAttr::Flags(flags),
            ]);
            attrs
        }
        IpAddr::V6(_) => {
            // Linux may report the following IPv6 address attributes, in order:
            // `IFA_LOCAL`, `IFA_ADDRESS`, `IFA_RT_PRIORITY`, `IFA_CACHEINFO`,
            // `IFA_FLAGS`, and `IFA_PROTO`.
            // TODO: Support `IFA_RT_PRIORITY` and `IFA_CACHEINFO`.
            // TODO: Support `IFA_PROTO` for non-loopback addresses.
            // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/ipv6/addrconf.c#L5143>.
            let mut attrs = vec![
                // When a peer address is configured,
                // `IFA_ADDRESS` is the peer address,
                // and `IFA_LOCAL` is the local address.
                // Otherwise, `IFA_ADDRESS` is the local address,
                // and `IFA_LOCAL` is omitted.
                // Since `Iface` does not support peer addresses,
                // report only `IFA_ADDRESS` with the local address.
                // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/ipv6/addrconf.c#L5189>.
                AddrAttr::Address(address),
                AddrAttr::Flags(flags),
            ];
            if address.is_loopback() {
                // Linux marks an IPv6 loopback address with `IFAPROT_KERNEL_LO`.
                // Reference: <https://elixir.bootlin.com/linux/v7.1/source/net/ipv6/addrconf.c#L3289>.
                attrs.push(AddrAttr::Protocol(AddrProtocol::KernelLoopback));
            }
            attrs
        }
    };

    AddrSegment::new(header, addr_message, attrs)
}
