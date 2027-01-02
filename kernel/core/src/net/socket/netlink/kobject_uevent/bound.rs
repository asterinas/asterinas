// SPDX-License-Identifier: MPL-2.0

use super::message::UeventMessage;
use crate::{
    events::IoEvents,
    net::socket::{
        netlink::{
            GroupIdSet, NETLINK_DEFAULT_MEM_LIMIT, NetlinkSocketAddr, common::BoundNetlink,
            options::NetlinkOptionSet,
        },
        util::{CUserCred, RecvFlags, RecvOutput, SendFlags, datagram_common},
    },
    prelude::*,
    process::posix_thread::AsPosixThread,
    util::{MultiRead, MultiWrite},
};

pub(super) type BoundNetlinkUevent = BoundNetlink<UeventMessage>;

impl datagram_common::Bound for BoundNetlinkUevent {
    type Endpoint = NetlinkSocketAddr;

    fn local_endpoint(&self) -> Self::Endpoint {
        self.handle.addr()
    }

    fn bind(&mut self, endpoint: &Self::Endpoint) -> Result<()> {
        self.bind_common(endpoint)
    }

    fn remote_endpoint(&self) -> Option<&Self::Endpoint> {
        Some(&self.remote_addr)
    }

    fn set_remote_endpoint(&mut self, endpoint: &Self::Endpoint) {
        self.remote_addr = *endpoint;
    }

    fn check_io_events(&self) -> IoEvents {
        self.check_io_events_common()
    }
}

impl datagram_common::SendRecv for BoundNetlinkUevent {
    type RecvMetadata = CUserCred;
    type SendOptions = NetlinkOptionSet;

    fn try_send(
        &self,
        reader: &mut dyn MultiRead,
        remote: &Self::Endpoint,
        flags: SendFlags,
        _options: Self::SendOptions,
    ) -> Result<usize> {
        // TODO: Deal with flags
        if !flags.is_all_supported() {
            warn!("unsupported flags: {:?}", flags);
        }

        if *remote == NetlinkSocketAddr::new_unspecified() {
            // FIXME: How to deal with sending message to kernel socket?
            // Here we simply ignore the message and return the message length.
            return Ok(reader.sum_lens());
        }

        // Select only the lowest set group bit.
        let dst_groups = GroupIdSet::new(remote.groups().as_u32().isolate_lowest_one());
        let dst_port = remote.port();

        let length = reader.sum_lens();
        if length > NETLINK_DEFAULT_MEM_LIMIT {
            return Err(errno!(EMSGSIZE, "the message is too large"));
        }

        // Include the destination group in the source address.
        let sender_port = self.handle.port();
        let src_addr = NetlinkSocketAddr::new(sender_port, dst_groups);

        let thread = current_thread!();
        let posix_thread = thread.as_posix_thread().unwrap();
        let cred = posix_thread.credentials();
        let src_cred = CUserCred::new(posix_thread.process().pid(), cred.ruid(), cred.rgid());

        let message = UeventMessage::read_from(reader, length, src_addr, src_cred)?;
        self.handle.send(dst_port, dst_groups, message)?;

        Ok(length)
    }

    fn try_recv(
        &self,
        writer: &mut dyn MultiWrite,
        flags: RecvFlags,
    ) -> Result<(RecvOutput, Self::Endpoint, Self::RecvMetadata)> {
        // TODO: Deal with other flags.
        if !flags.is_all_supported() {
            warn!("unsupported flags: {:?}", flags);
        }

        let mut receive_queue = self.receive_queue.lock();

        receive_queue.dequeue_if(|response, response_len| {
            let copied_len = response_len.min(writer.sum_lens());
            response.write_to(writer)?;

            let remote = *response.src_addr();

            let should_dequeue = flags.receive_behavior().will_consume_data();
            let output = RecvOutput::new_for_packet(flags, copied_len, response_len);
            Ok((should_dequeue, (output, remote, response.src_cred())))
        })
    }
}
