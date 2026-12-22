// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <arpa/inet.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

#define PAYLOAD "abcdef"
#define PAYLOAD_LEN 6
#define SHORT_LEN 3

static ssize_t recvmsg_with_flags(int fd, int flags, char *buf, size_t len,
				  int *msg_flags)
{
	struct iovec iov = { .iov_base = buf, .iov_len = len };
	struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
	ssize_t ret = recvmsg(fd, &msg, flags);

	if (ret >= 0)
		*msg_flags = msg.msg_flags;
	return ret;
}

FN_TEST(tcp_msg_trunc)
{
	int listener;
	int send_fd;
	int recv_fd;
	int msg_flags = 0;
	char buf[PAYLOAD_LEN] = {};
	struct sockaddr_in addr = { .sin_family = AF_INET };
	socklen_t addr_len = sizeof(addr);

	listener = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM, 0));
	send_fd = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM, 0));

	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	ASSERT_SUCC(bind(listener, (struct sockaddr *)&addr, sizeof(addr)));
	ASSERT_SUCC(getsockname(listener, (struct sockaddr *)&addr, &addr_len));
	ASSERT_SUCC(listen(listener, 1));
	ASSERT_SUCC(connect(send_fd, (struct sockaddr *)&addr, addr_len));
	recv_fd = ASSERT_SUCC(accept(listener, NULL, NULL));
	ASSERT_SUCC(close(listener));

	ASSERT_RES(send(send_fd, PAYLOAD, PAYLOAD_LEN, 0), _ret == PAYLOAD_LEN);
	memset(buf, 'X', SHORT_LEN);
	ASSERT_RES(recvmsg_with_flags(recv_fd, MSG_TRUNC, buf, SHORT_LEN,
				      &msg_flags),
		   _ret == SHORT_LEN && (msg_flags & MSG_TRUNC) == 0 &&
			   memcmp(buf, "XXX", SHORT_LEN) == 0);
	memset(buf, 0, sizeof(buf));
	ASSERT_RES(recv(recv_fd, buf, sizeof(buf), 0),
		   _ret == PAYLOAD_LEN - SHORT_LEN &&
			   memcmp(buf, PAYLOAD + SHORT_LEN,
				  PAYLOAD_LEN - SHORT_LEN) == 0);

	ASSERT_RES(send(send_fd, PAYLOAD, PAYLOAD_LEN, 0), _ret == PAYLOAD_LEN);
	memset(buf, 'X', SHORT_LEN);
	ASSERT_RES(recvmsg_with_flags(recv_fd, MSG_PEEK | MSG_TRUNC, buf,
				      SHORT_LEN, &msg_flags),
		   _ret == SHORT_LEN && (msg_flags & MSG_TRUNC) == 0 &&
			   memcmp(buf, "XXX", SHORT_LEN) == 0);
	memset(buf, 0, sizeof(buf));
	ASSERT_RES(recv(recv_fd, buf, sizeof(buf), 0),
		   _ret == PAYLOAD_LEN &&
			   memcmp(buf, PAYLOAD, PAYLOAD_LEN) == 0);

	ASSERT_SUCC(close(send_fd));
	ASSERT_SUCC(close(recv_fd));
}

FN_TEST(udp_msg_trunc)
{
	int send_fd;
	int recv_fd;
	int msg_flags = 0;
	char buf[PAYLOAD_LEN] = {};
	struct sockaddr_in addr = { .sin_family = AF_INET };
	socklen_t addr_len = sizeof(addr);

	send_fd = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	recv_fd = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0));

	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	ASSERT_SUCC(bind(recv_fd, (struct sockaddr *)&addr, sizeof(addr)));
	ASSERT_SUCC(getsockname(recv_fd, (struct sockaddr *)&addr, &addr_len));
	ASSERT_SUCC(connect(send_fd, (struct sockaddr *)&addr, addr_len));

	ASSERT_RES(send(send_fd, PAYLOAD, PAYLOAD_LEN, 0), _ret == PAYLOAD_LEN);
	ASSERT_RES(recvmsg_with_flags(recv_fd, 0, buf, SHORT_LEN, &msg_flags),
		   _ret == SHORT_LEN && (msg_flags & MSG_TRUNC) != 0 &&
			   memcmp(buf, PAYLOAD, SHORT_LEN) == 0);

	ASSERT_RES(send(send_fd, PAYLOAD, PAYLOAD_LEN, 0), _ret == PAYLOAD_LEN);
	memset(buf, 0, sizeof(buf));
	msg_flags = 0;
	ASSERT_RES(recvmsg_with_flags(recv_fd, MSG_TRUNC, buf, SHORT_LEN,
				      &msg_flags),
		   _ret == PAYLOAD_LEN && (msg_flags & MSG_TRUNC) != 0 &&
			   memcmp(buf, PAYLOAD, SHORT_LEN) == 0);
	ASSERT_ERRNO(recv(recv_fd, buf, sizeof(buf), 0), EAGAIN);

	ASSERT_RES(send(send_fd, PAYLOAD, PAYLOAD_LEN, 0), _ret == PAYLOAD_LEN);
	memset(buf, 0, sizeof(buf));
	msg_flags = 0;
	ASSERT_RES(recvmsg_with_flags(recv_fd, MSG_PEEK | MSG_TRUNC, buf,
				      SHORT_LEN, &msg_flags),
		   _ret == PAYLOAD_LEN && (msg_flags & MSG_TRUNC) != 0 &&
			   memcmp(buf, PAYLOAD, SHORT_LEN) == 0);
	memset(buf, 0, sizeof(buf));
	ASSERT_RES(recv(recv_fd, buf, sizeof(buf), 0),
		   _ret == PAYLOAD_LEN &&
			   memcmp(buf, PAYLOAD, PAYLOAD_LEN) == 0);

	ASSERT_SUCC(close(send_fd));
	ASSERT_SUCC(close(recv_fd));
}

FN_TEST(unix_record_msg_trunc)
{
	int types[] = { SOCK_SEQPACKET, SOCK_DGRAM, SOCK_RAW };

	for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
		int fds[2] = { -1, -1 };
		int msg_flags = 0;
		char buf[PAYLOAD_LEN] = {};

		ASSERT_SUCC(
			socketpair(AF_UNIX, types[i] | SOCK_NONBLOCK, 0, fds));

		ASSERT_RES(send(fds[0], PAYLOAD, PAYLOAD_LEN, 0),
			   _ret == PAYLOAD_LEN);
		ASSERT_RES(recvmsg_with_flags(fds[1], MSG_TRUNC, buf, SHORT_LEN,
					      &msg_flags),
			   _ret == PAYLOAD_LEN &&
				   (msg_flags & MSG_TRUNC) != 0 &&
				   memcmp(buf, PAYLOAD, SHORT_LEN) == 0);
		ASSERT_ERRNO(recv(fds[1], buf, sizeof(buf), 0), EAGAIN);

		ASSERT_SUCC(close(fds[0]));
		ASSERT_SUCC(close(fds[1]));
	}
}

static int send_getlink_request(int fd, unsigned int seq)
{
	struct {
		struct nlmsghdr hdr;
		struct ifinfomsg info;
	} req = {
		.hdr = {
			.nlmsg_len = sizeof(req),
			.nlmsg_type = RTM_GETLINK,
			.nlmsg_flags = NLM_F_REQUEST,
			.nlmsg_seq = seq,
		},
		.info = {
			.ifi_family = AF_UNSPEC,
			.ifi_change = 0xffffffff,
		},
	};

	return send(fd, &req, sizeof(req), 0) == sizeof(req) ? 0 : -1;
}

FN_TEST(netlink_msg_trunc)
{
	int types[] = { SOCK_RAW, SOCK_DGRAM };
	struct sockaddr_nl addr = { .nl_family = AF_NETLINK };

	for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
		int fd;
		int msg_flags = 0;
		char buf[sizeof(struct nlmsghdr)] = {};

		fd = ASSERT_SUCC(socket(AF_NETLINK, types[i] | SOCK_NONBLOCK,
					NETLINK_ROUTE));
		ASSERT_SUCC(bind(fd, (struct sockaddr *)&addr, sizeof(addr)));

		ASSERT_RES(send_getlink_request(fd, i + 1), _ret == 0);
		ASSERT_RES(recvmsg_with_flags(fd, MSG_TRUNC, buf, sizeof(buf),
					      &msg_flags),
			   _ret > (ssize_t)sizeof(buf) &&
				   (msg_flags & MSG_TRUNC) != 0);
		ASSERT_ERRNO(recv(fd, buf, sizeof(buf), 0), EAGAIN);

		ASSERT_SUCC(close(fd));
	}
}
