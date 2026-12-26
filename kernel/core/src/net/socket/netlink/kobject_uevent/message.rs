// SPDX-License-Identifier: MPL-2.0

use ostd::mm::{FrameAllocOptions, Segment, io::util::HasVmReaderWriter};

use crate::{
    net::socket::{
        netlink::{NetlinkSocketAddr, receiver::QueueableMessage, table::MulticastMessage},
        util::CUserCred,
    },
    prelude::*,
    util::{MultiRead, MultiWrite},
};

/// A uevent message.
///
/// Note that uevent messages are not the same as common netlink messages.
/// It does not have a netlink header.
#[derive(Clone, Debug)]
pub(crate) struct UeventMessage {
    raw: UeventPayload,
    src_addr: NetlinkSocketAddr,
    src_cred: CUserCred,
}

#[derive(Clone, Debug)]
enum UeventPayload {
    Small(Arc<[u8]>),
    Large { segment: Segment<()>, len: usize },
}

impl UeventMessage {
    /// Creates a new uevent message.
    pub(super) fn new(payload: Vec<u8>, src_addr: NetlinkSocketAddr, src_cred: CUserCred) -> Self {
        Self {
            raw: UeventPayload::Small(payload.into()),
            src_addr,
            src_cred,
        }
    }

    pub(super) fn read_from(
        reader: &mut dyn MultiRead,
        len: usize,
        src_addr: NetlinkSocketAddr,
        src_cred: CUserCred,
    ) -> Result<Self> {
        if len < PAGE_SIZE {
            let mut payload = vec![0; len];
            reader.read(&mut VmWriter::from(payload.as_mut_slice()))?;
            return Ok(Self::new(payload, src_addr, src_cred));
        }

        let segment = FrameAllocOptions::new()
            .zeroed(false)
            .alloc_segment(len.div_ceil(PAGE_SIZE))?;
        reader.read(segment.writer().limit(len))?;

        Ok(Self {
            raw: UeventPayload::Large { segment, len },
            src_addr,
            src_cred,
        })
    }

    /// Returns the source address of the uevent message.
    pub(super) fn src_addr(&self) -> &NetlinkSocketAddr {
        &self.src_addr
    }

    /// Returns the sender's credentials.
    pub(super) fn src_cred(&self) -> CUserCred {
        self.src_cred
    }

    /// Writes the uevent to the given `writer`.
    pub(super) fn write_to(&self, writer: &mut dyn MultiWrite) -> Result<()> {
        let _nbytes = match &self.raw {
            UeventPayload::Small(payload) => writer.write(&mut VmReader::from(payload.as_ref()))?,
            UeventPayload::Large { segment, len } => writer.write(segment.reader().limit(*len))?,
        };
        // `_nbytes` may be smaller than the message size. We ignore it to truncate the message.

        Ok(())
    }
}

impl QueueableMessage for UeventMessage {
    fn total_len(&self) -> usize {
        match &self.raw {
            UeventPayload::Small(payload) => payload.len(),
            UeventPayload::Large { len, .. } => *len,
        }
    }
}

impl MulticastMessage for UeventMessage {}
