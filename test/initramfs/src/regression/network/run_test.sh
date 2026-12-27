#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

./tcp_server &
sleep 0.2
./tcp_client

./udp_server &
sleep 0.2
./udp_client

./unix_server &
sleep 0.2
./unix_client

./broadcast_complex
./listen_backlog
./msg_peek
./msg_trunc
./privileged_ports
./send_buf_full
./sendmmsg
./scm_rights_cloexec
./socketpair
./socket_ioctl
./sockoption
./sockoption_short
./sockoption_unix
./tcp_accept_reset
./tcp_err
./tcp_poll
./tcp_reuseaddr
./tcp_wrapped_buffer_io
./udp_broadcast
./udp_err
./unix_datagram_err
./unix_seqpacket_err
./unix_stream_err

./netlink_padding
./netlink_route
./netlink_sockoption
./rtnl_err
./uevent_err
./uevent_userspace
