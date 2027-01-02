// SPDX-License-Identifier: MPL-2.0

use super::message::{RtnlMessage, RtnlSegment};
use crate::{
    events::IoEvents,
    net::socket::{
        netlink::{
            NetlinkSocketAddr,
            common::BoundNetlink,
            message::{ContinueRead, ProtocolSegment},
            options::NetlinkOptionSet,
            route::kernel::get_netlink_route_kernel,
        },
        util::{CUserCred, RecvFlags, RecvOutput, SendFlags, datagram_common},
    },
    prelude::*,
    util::{MultiRead, MultiWrite},
};

pub(super) type BoundNetlinkRoute = BoundNetlink<RtnlMessage>;

impl datagram_common::Bound for BoundNetlinkRoute {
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

impl datagram_common::SendRecv for BoundNetlinkRoute {
    type RecvMetadata = CUserCred;
    type SendOptions = NetlinkOptionSet;

    fn try_send(
        &self,
        reader: &mut dyn MultiRead,
        remote: &Self::Endpoint,
        flags: SendFlags,
        options: Self::SendOptions,
    ) -> Result<usize> {
        // TODO: Deal with flags
        if !flags.is_all_supported() {
            warn!("unsupported flags: {:?}", flags);
        }

        // TODO: Further check whether other socket address can be supported.
        if *remote != NetlinkSocketAddr::new_unspecified() {
            return Err(errno!(
                ECONNREFUSED,
                "sending netlink route messages to user space is not supported"
            ));
        }

        let sum_lens = reader.sum_lens();

        let local_port = self.handle.port();
        let rtnl_kernel = get_netlink_route_kernel();
        let strict_check = options.strict_check();

        loop {
            let mut segment = match RtnlSegment::read_from(reader, strict_check) {
                Ok(ContinueRead::Parsed(seg)) => seg,
                // There is at least a valid segment header, so we can create an error segment to
                // report any errors found while parsing the segment body or attributes.
                Ok(ContinueRead::SkippedInvalid(err_segment)) => {
                    rtnl_kernel.report_error(err_segment, local_port);
                    continue;
                }
                // EFAULT indicates an error occurred while copying data from user space,
                // and this error should be returned back to user space.
                Err(err) if err.error() == Errno::EFAULT => {
                    return Err(err);
                }
                // There isn't a valid segment header. Either there are no more bytes to read, or
                // the header is corrupted. These errors are not recoverable, so we abort the loop.
                Err(_) => break,
            };

            // The header's PID should be the sender's port ID.
            // However, the sender can also leave it unspecified.
            // In such cases, we will manually set the PID to the sender's port ID.
            let header = segment.header_mut();
            if header.pid == 0 {
                header.pid = local_port;
            }

            rtnl_kernel.handle_request(&segment, local_port, strict_check);
        }

        Ok(sum_lens)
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

            // TODO: The message can only come from kernel socket currently.
            let remote = NetlinkSocketAddr::new_unspecified();

            let should_dequeue = flags.receive_behavior().will_consume_data();
            let output = RecvOutput::new_for_packet(flags, copied_len, response_len);
            Ok((should_dequeue, (output, remote, CUserCred::new_kernel())))
        })
    }
}
