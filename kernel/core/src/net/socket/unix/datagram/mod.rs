// SPDX-License-Identifier: MPL-2.0

mod message;
mod socket;

pub(in crate::net) use message::UNIX_DATAGRAM_DEFAULT_BUF_SIZE;
pub(super) use message::is_bound_at;
pub(crate) use socket::UnixDatagramSocket;
