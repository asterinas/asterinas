// SPDX-License-Identifier: MPL-2.0

#![short_vis_path::add(route)]

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use zerocopy::Immutable;

use crate::{
    net::socket::netlink::{
        message::{Attribute, CAttrHeader, ContinueAttrRead},
        route::message::AddrMessageFlags,
    },
    prelude::*,
    util::MultiRead,
};

/// Address-related attributes.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.13/source/include/uapi/linux/if_addr.h#L26>.
#[expect(non_camel_case_types)]
#[expect(clippy::upper_case_acronyms)]
#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(in route) enum AddrAttrClass {
    UNSPEC = 0,
    ADDRESS = 1,
    LOCAL = 2,
    LABEL = 3,
    BROADCAST = 4,
    ANYCAST = 5,
    CACHEINFO = 6,
    MULTICAST = 7,
    FLAGS = 8,
    RT_PRIORITY = 9,
    TARGET_NETNSID = 10,
    PROTO = 11,
}

/// The source protocol of an interface address.
///
/// Reference: <https://elixir.bootlin.com/linux/v7.1/source/include/uapi/linux/if_addr.h#L73>.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Immutable, IntoBytes)]
pub(crate) enum AddrProtocol {
    /// An unspecified address source.
    Unspecified = 0,
    /// A loopback address configured by the kernel.
    KernelLoopback = 1,
    /// An address configured by the kernel from a Router Advertisement.
    KernelRouterAdvertisement = 2,
    /// A link-local address configured by the kernel.
    KernelLinkLocal = 3,
}

#[derive(Debug)]
pub(crate) enum AddrAttr {
    Address(IpAddr),
    Broadcast(Ipv4Addr),
    Flags(AddrMessageFlags),
    Label(CString),
    Local(IpAddr),
    Protocol(AddrProtocol),
}

impl AddrAttr {
    pub(in route) fn class(&self) -> AddrAttrClass {
        match self {
            AddrAttr::Address(_) => AddrAttrClass::ADDRESS,
            AddrAttr::Broadcast(_) => AddrAttrClass::BROADCAST,
            AddrAttr::Flags(_) => AddrAttrClass::FLAGS,
            AddrAttr::Label(_) => AddrAttrClass::LABEL,
            AddrAttr::Local(_) => AddrAttrClass::LOCAL,
            AddrAttr::Protocol(_) => AddrAttrClass::PROTO,
        }
    }
}

impl Attribute for AddrAttr {
    fn type_(&self) -> u16 {
        self.class() as u16
    }

    fn payload_as_bytes(&self) -> &[u8] {
        match self {
            AddrAttr::Address(address) => address.as_octets(),
            AddrAttr::Broadcast(address) => address.as_octets(),
            AddrAttr::Flags(flags) => flags.as_bytes(),
            AddrAttr::Label(label) => label.as_bytes_with_nul(),
            AddrAttr::Local(address) => address.as_octets(),
            AddrAttr::Protocol(protocol) => protocol.as_bytes(),
        }
    }

    fn read_from(header: &CAttrHeader, reader: &mut dyn MultiRead) -> Result<ContinueAttrRead<Self>>
    where
        Self: Sized,
    {
        let payload_len = header.payload_len();

        let Ok(class) = AddrAttrClass::try_from(header.type_()) else {
            // Unknown attributes should be ignored.
            // Reference: <https://docs.kernel.org/userspace-api/netlink/intro.html#unknown-attributes>.
            reader.skip_some(payload_len);
            return Ok(ContinueAttrRead::SkippedUnsupported);
        };

        match (class, payload_len) {
            (AddrAttrClass::ADDRESS | AddrAttrClass::LOCAL, 4) => {
                let mut bytes = [0u8; 4];
                let mut writer = VmWriter::from(&mut bytes[..]);
                reader.read(&mut writer)?;
                let addr = IpAddr::V4(Ipv4Addr::from(bytes));
                Ok(ContinueAttrRead::Parsed(
                    if class == AddrAttrClass::ADDRESS {
                        AddrAttr::Address(addr)
                    } else {
                        AddrAttr::Local(addr)
                    },
                ))
            }
            (AddrAttrClass::ADDRESS | AddrAttrClass::LOCAL, 16) => {
                let mut bytes = [0u8; 16];
                let mut writer = VmWriter::from(&mut bytes[..]);
                reader.read(&mut writer)?;
                let addr = IpAddr::V6(Ipv6Addr::from(bytes));
                Ok(ContinueAttrRead::Parsed(
                    if class == AddrAttrClass::ADDRESS {
                        AddrAttr::Address(addr)
                    } else {
                        AddrAttr::Local(addr)
                    },
                ))
            }
            (AddrAttrClass::BROADCAST, 4) => {
                let mut bytes = [0u8; 4];
                let mut writer = VmWriter::from(&mut bytes[..]);
                reader.read(&mut writer)?;
                Ok(ContinueAttrRead::Parsed(AddrAttr::Broadcast(
                    Ipv4Addr::from(bytes),
                )))
            }
            (AddrAttrClass::LABEL, 1..=32) => {
                let mut bytes = Vec::new();
                bytes.resize(payload_len, 0);
                let mut writer = VmWriter::from(&mut bytes[..]);
                reader.read(&mut writer)?;
                if !bytes.contains(&0) {
                    return Ok(ContinueAttrRead::SkippedInvalid(errno!(
                        ERANGE,
                        "the address attribute is invalid",
                    )));
                }
                while bytes.last() == Some(&0) {
                    bytes.pop();
                }
                match CString::new(bytes) {
                    Ok(name) => Ok(ContinueAttrRead::Parsed(AddrAttr::Label(name))),
                    Err(_) => Ok(ContinueAttrRead::SkippedInvalid(errno!(
                        ERANGE,
                        "the address attribute is invalid",
                    ))),
                }
            }
            (AddrAttrClass::PROTO, 1) => {
                let value = reader.read_val_opt::<u8>()?.unwrap();
                let protocol = match value {
                    0 => AddrProtocol::Unspecified,
                    1 => AddrProtocol::KernelLoopback,
                    2 => AddrProtocol::KernelRouterAdvertisement,
                    3 => AddrProtocol::KernelLinkLocal,
                    _ => return Ok(ContinueAttrRead::SkippedUnsupported),
                };
                Ok(ContinueAttrRead::Parsed(AddrAttr::Protocol(protocol)))
            }
            (
                AddrAttrClass::ADDRESS
                | AddrAttrClass::LOCAL
                | AddrAttrClass::BROADCAST
                | AddrAttrClass::LABEL,
                _,
            ) => {
                warn!("address attribute {:?} contains invalid payload", class);
                reader.skip_some(payload_len);
                Ok(ContinueAttrRead::SkippedInvalid(errno!(
                    ERANGE,
                    "the address attribute is invalid",
                )))
            }
            (AddrAttrClass::TARGET_NETNSID, 4) => {
                reader.skip_some(payload_len);
                // TODO: Parse the network namespace ID once we support network namespaces.
                Ok(ContinueAttrRead::SkippedUnsupported)
            }
            (AddrAttrClass::TARGET_NETNSID, _) => {
                warn!("address attribute {:?} contains invalid payload", class);
                reader.skip_some(payload_len);
                Ok(ContinueAttrRead::SkippedInvalid(errno!(
                    ERANGE,
                    "the address attribute is invalid",
                )))
            }
            _ => {
                warn!("address attribute {:?} is not supported", class);
                reader.skip_some(payload_len);
                Ok(ContinueAttrRead::SkippedUnsupported)
            }
        }
    }
}
