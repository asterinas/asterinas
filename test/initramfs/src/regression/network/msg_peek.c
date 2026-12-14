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
#define APPEND_SETTLE_USEC 100000
#define SHORT_LEN 3

#define TCP_WAIT_APPENDED_READABLE()                        \
	do {                                                \
		/*                                        \
		 * `poll` cannot wait for the suffix here \
		 * because the peeked prefix keeps the    \
		 * receive side readable.                 \
		 */ \
		ASSERT_SUCC(usleep(APPEND_SETTLE_USEC));    \
	} while (0)

#define UNIX_STREAM_WAIT_APPENDED_READABLE() \
	ASSERT_SUCC(usleep(APPEND_SETTLE_USEC))

#define UNIX_STREAM_CONNECT()                                          \
	do {                                                           \
		int fds[2] = { -1, -1 };                               \
		ASSERT_SUCC(socketpair(AF_UNIX, SOCK_STREAM, 0, fds)); \
		send_fd = fds[0];                                      \
		recv_fd = fds[1];                                      \
	} while (0)

#define SOCKETPAIR_CONNECT(socket_type) \
	ASSERT_SUCC(socketpair(AF_UNIX, (socket_type), 0, fds))

#define SOCKETPAIR_CLOSE()                  \
	do {                                \
		ASSERT_SUCC(close(fds[0])); \
		ASSERT_SUCC(close(fds[1])); \
	} while (0)

#define SOCKETPAIR_SEND(offset, len)                           \
	ASSERT_RES(send(fds[0], PAYLOAD + (offset), (len), 0), \
		   _ret == (ssize_t)(len))

#define SOCKETPAIR_PEEK(offset, len)                                         \
	do {                                                                 \
		memset(buf, 0, sizeof(buf));                                 \
		msg_flags = 0;                                               \
		ASSERT_RES(peek_message(fds[1], buf, (len), &msg_flags),     \
			   _ret == (ssize_t)(len) &&                         \
				   (msg_flags & MSG_TRUNC) == 0 &&           \
				   memcmp(buf, PAYLOAD + (offset), (len)) == \
					   0);                               \
	} while (0)

#define SOCKETPAIR_RECV(offset, len)                                         \
	do {                                                                 \
		memset(buf, 0, sizeof(buf));                                 \
		ASSERT_RES(recv(fds[1], buf, (len), 0),                      \
			   _ret == (ssize_t)(len) &&                         \
				   memcmp(buf, PAYLOAD + (offset), (len)) == \
					   0);                               \
	} while (0)

static ssize_t peek_message(int fd, char *buf, size_t len, int *msg_flags)
{
	struct iovec iov = { .iov_base = buf, .iov_len = len };
	struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
	ssize_t ret = recvmsg(fd, &msg, MSG_PEEK);

	if (ret >= 0)
		*msg_flags = msg.msg_flags;
	return ret;
}

static void create_tcp_pair(int *send_fd, int *recv_fd)
{
	struct sockaddr_in addr = { .sin_family = AF_INET };
	socklen_t addr_len = sizeof(addr);
	int listener = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM, 0));

	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	ASSERT_SUCC(bind(listener, (struct sockaddr *)&addr, addr_len));
	ASSERT_SUCC(getsockname(listener, (struct sockaddr *)&addr, &addr_len));
	ASSERT_SUCC(listen(listener, 1));

	*send_fd = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM, 0));
	ASSERT_SUCC(connect(*send_fd, (struct sockaddr *)&addr, addr_len));
	*recv_fd = ASSERT_SUCC(accept(listener, NULL, NULL));

	ASSERT_SUCC(close(listener));
}

#define PREFIX tcp_
#define CONNECT() create_tcp_pair(&send_fd, &recv_fd)
#define WAIT_APPENDED_READABLE() TCP_WAIT_APPENDED_READABLE()
#include "msg_peek_stream.h"
#undef PREFIX
#undef CONNECT
#undef WAIT_APPENDED_READABLE

FN_TEST(udp_msg_peek)
{
	int send_fd;
	int recv_fd;
	int msg_flags = 0;
	char buf[PAYLOAD_LEN] = {};
	struct sockaddr_in addr = { .sin_family = AF_INET };
	socklen_t addr_len = sizeof(addr);

	send_fd = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	recv_fd = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));

	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	ASSERT_SUCC(bind(recv_fd, (struct sockaddr *)&addr, sizeof(addr)));
	ASSERT_SUCC(getsockname(recv_fd, (struct sockaddr *)&addr, &addr_len));
	ASSERT_SUCC(connect(send_fd, (struct sockaddr *)&addr, addr_len));

	ASSERT_RES(send(send_fd, PAYLOAD, PAYLOAD_LEN, 0), _ret == PAYLOAD_LEN);

	// Peeking a datagram must not consume the datagram.
	ASSERT_RES(peek_message(recv_fd, buf, PAYLOAD_LEN, &msg_flags),
		   _ret == PAYLOAD_LEN && (msg_flags & MSG_TRUNC) == 0 &&
			   memcmp(buf, PAYLOAD, PAYLOAD_LEN) == 0);

	memset(buf, 0, sizeof(buf));
	ASSERT_RES(recv(recv_fd, buf, sizeof(buf), 0),
		   _ret == PAYLOAD_LEN &&
			   memcmp(buf, PAYLOAD, PAYLOAD_LEN) == 0);

	ASSERT_SUCC(close(send_fd));
	ASSERT_SUCC(close(recv_fd));
}

#define PREFIX unix_stream_
#define CONNECT() UNIX_STREAM_CONNECT()
#define WAIT_APPENDED_READABLE() UNIX_STREAM_WAIT_APPENDED_READABLE()
#include "msg_peek_stream.h"
#undef PREFIX
#undef CONNECT
#undef WAIT_APPENDED_READABLE

FN_TEST(unix_stream_msg_peek_with_passcred)
{
	int fds[2] = { -1, -1 };
	int optval = 1;
	char buf[PAYLOAD_LEN] = {};
	char control[CMSG_SPACE(sizeof(struct ucred))] = {};
	struct iovec iov = { .iov_base = buf, .iov_len = sizeof(buf) };
	struct msghdr msg = {
		.msg_iov = &iov,
		.msg_iovlen = 1,
		.msg_control = control,
		.msg_controllen = sizeof(control),
	};

	ASSERT_SUCC(socketpair(AF_UNIX, SOCK_STREAM, 0, fds));
	ASSERT_SUCC(setsockopt(fds[1], SOL_SOCKET, SO_PASSCRED, &optval,
			       sizeof(optval)));

	ASSERT_RES(send(fds[0], PAYLOAD, SHORT_LEN, 0), _ret == SHORT_LEN);
	ASSERT_RES(send(fds[0], PAYLOAD + SHORT_LEN, PAYLOAD_LEN - SHORT_LEN,
			0),
		   _ret == PAYLOAD_LEN - SHORT_LEN);

	ASSERT_RES(recvmsg(fds[1], &msg, MSG_PEEK),
		   _ret == PAYLOAD_LEN && (msg.msg_flags & MSG_CTRUNC) == 0 &&
			   memcmp(buf, PAYLOAD, PAYLOAD_LEN) == 0);
	struct cmsghdr *cmsg = CMSG_FIRSTHDR(&msg);
	ASSERT(cmsg != NULL && cmsg->cmsg_level == SOL_SOCKET &&
	       cmsg->cmsg_type == SCM_CREDENTIALS &&
	       cmsg->cmsg_len >= CMSG_LEN(sizeof(struct ucred)));

	memset(buf, 0, sizeof(buf));
	ASSERT_RES(recv(fds[1], buf, sizeof(buf), 0),
		   _ret == PAYLOAD_LEN &&
			   memcmp(buf, PAYLOAD, PAYLOAD_LEN) == 0);

	ASSERT_SUCC(close(fds[0]));
	ASSERT_SUCC(close(fds[1]));
}

FN_TEST(unix_seqpacket_msg_peek)
{
	int fds[2] = { -1, -1 };
	int msg_flags = 0;
	char buf[PAYLOAD_LEN * 2] = {};

	SOCKETPAIR_CONNECT(SOCK_SEQPACKET);

	SOCKETPAIR_SEND(0, PAYLOAD_LEN);

	SOCKETPAIR_PEEK(0, PAYLOAD_LEN);

	SOCKETPAIR_RECV(0, PAYLOAD_LEN);

	SOCKETPAIR_SEND(0, PAYLOAD_LEN);
	SOCKETPAIR_SEND(SHORT_LEN, PAYLOAD_LEN - SHORT_LEN);

	memset(buf, 0, sizeof(buf));
	msg_flags = 0;
	ASSERT_RES(peek_message(fds[1], buf, sizeof(buf), &msg_flags),
		   _ret == PAYLOAD_LEN && (msg_flags & MSG_TRUNC) == 0 &&
			   memcmp(buf, PAYLOAD, PAYLOAD_LEN) == 0);

	SOCKETPAIR_RECV(0, PAYLOAD_LEN);
	SOCKETPAIR_RECV(SHORT_LEN, PAYLOAD_LEN - SHORT_LEN);

	SOCKETPAIR_CLOSE();
}

FN_TEST(unix_seqpacket_msg_peek_with_scm_rights)
{
	int fds[2] = { -1, -1 };
	int pipe_fds[2] = { -1, -1 };
	int *cdata;
	char buf[1] = {};
	char control[CMSG_SPACE(sizeof(int))] = {};
	struct iovec iov = { .iov_base = buf, .iov_len = 0 };
	struct msghdr msg = {
		.msg_iov = &iov,
		.msg_iovlen = 1,
		.msg_control = control,
		.msg_controllen = sizeof(control),
	};
	struct cmsghdr *chdr = CMSG_FIRSTHDR(&msg);
	int peeked_fd;
	int received_fd;

	ASSERT_SUCC(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, fds));
	ASSERT_SUCC(pipe(pipe_fds));

	chdr->cmsg_level = SOL_SOCKET;
	chdr->cmsg_type = SCM_RIGHTS;
	chdr->cmsg_len = CMSG_LEN(sizeof(int));
	cdata = (int *)CMSG_DATA(chdr);
	cdata[0] = pipe_fds[0];
	ASSERT_RES(sendmsg(fds[0], &msg, 0), _ret == 0);

	memset(control, 0, sizeof(control));
	msg.msg_controllen = sizeof(control);
	ASSERT_RES(recvmsg(fds[1], &msg, MSG_PEEK),
		   _ret == 0 && (msg.msg_flags & MSG_CTRUNC) == 0 &&
			   (chdr = CMSG_FIRSTHDR(&msg)) &&
			   chdr->cmsg_level == SOL_SOCKET &&
			   chdr->cmsg_type == SCM_RIGHTS &&
			   chdr->cmsg_len >= CMSG_LEN(sizeof(int)));
	cdata = (int *)CMSG_DATA(chdr);
	peeked_fd = cdata[0];

	ASSERT_RES(write(pipe_fds[1], "p", 1), _ret == 1);
	ASSERT_RES(read(peeked_fd, buf, 1), _ret == 1 && buf[0] == 'p');

	memset(control, 0, sizeof(control));
	msg.msg_controllen = sizeof(control);
	ASSERT_RES(recvmsg(fds[1], &msg, 0),
		   _ret == 0 && (msg.msg_flags & MSG_CTRUNC) == 0 &&
			   (chdr = CMSG_FIRSTHDR(&msg)) &&
			   chdr->cmsg_level == SOL_SOCKET &&
			   chdr->cmsg_type == SCM_RIGHTS &&
			   chdr->cmsg_len >= CMSG_LEN(sizeof(int)));
	cdata = (int *)CMSG_DATA(chdr);
	received_fd = cdata[0];

	ASSERT_RES(write(pipe_fds[1], "r", 1), _ret == 1);
	ASSERT_RES(read(received_fd, buf, 1), _ret == 1 && buf[0] == 'r');

	ASSERT_SUCC(close(peeked_fd));
	ASSERT_SUCC(close(received_fd));
	ASSERT_SUCC(close(pipe_fds[0]));
	ASSERT_SUCC(close(pipe_fds[1]));
	ASSERT_SUCC(close(fds[0]));
	ASSERT_SUCC(close(fds[1]));
}

FN_TEST(unix_dgram_msg_peek)
{
	int fds[2] = { -1, -1 };
	int msg_flags = 0;
	char buf[PAYLOAD_LEN] = {};

	SOCKETPAIR_CONNECT(SOCK_DGRAM);

	SOCKETPAIR_SEND(0, PAYLOAD_LEN);

	SOCKETPAIR_PEEK(0, PAYLOAD_LEN);
	SOCKETPAIR_RECV(0, PAYLOAD_LEN);

	SOCKETPAIR_CLOSE();
}

FN_TEST(unix_raw_msg_peek)
{
	int fds[2] = { -1, -1 };
	int msg_flags = 0;
	char buf[PAYLOAD_LEN] = {};

	SOCKETPAIR_CONNECT(SOCK_RAW);

	SOCKETPAIR_SEND(0, PAYLOAD_LEN);

	SOCKETPAIR_PEEK(0, PAYLOAD_LEN);
	SOCKETPAIR_RECV(0, PAYLOAD_LEN);

	SOCKETPAIR_CLOSE();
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

FN_TEST(netlink_raw_msg_peek)
{
	struct sockaddr_nl addr = { .nl_family = AF_NETLINK };
	int fd;
	int msg_flags = 0;
	char peek_buf[8192] = {};
	char recv_buf[8192] = {};
	ssize_t peek_len;

	fd = ASSERT_SUCC(socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE));
	ASSERT_SUCC(bind(fd, (struct sockaddr *)&addr, sizeof(addr)));

	ASSERT_RES(send_getlink_request(fd, 1), _ret == 0);

	peek_len = ASSERT_RES(peek_message(fd, peek_buf, sizeof(peek_buf),
					   &msg_flags),
			      _ret > 0 && (msg_flags & MSG_TRUNC) == 0);

	ASSERT_RES(recv(fd, recv_buf, sizeof(recv_buf), 0),
		   _ret == peek_len &&
			   memcmp(recv_buf, peek_buf, peek_len) == 0);

	ASSERT_SUCC(close(fd));
}

FN_TEST(netlink_dgram_msg_peek)
{
	struct sockaddr_nl addr = { .nl_family = AF_NETLINK };
	int fd;
	int msg_flags = 0;
	char peek_buf[8192] = {};
	char recv_buf[8192] = {};
	ssize_t peek_len;

	fd = ASSERT_SUCC(socket(AF_NETLINK, SOCK_DGRAM, NETLINK_ROUTE));
	ASSERT_SUCC(bind(fd, (struct sockaddr *)&addr, sizeof(addr)));

	ASSERT_RES(send_getlink_request(fd, 2), _ret == 0);

	peek_len = ASSERT_RES(peek_message(fd, peek_buf, sizeof(peek_buf),
					   &msg_flags),
			      _ret > 0 && (msg_flags & MSG_TRUNC) == 0);

	ASSERT_RES(recv(fd, recv_buf, sizeof(recv_buf), 0),
		   _ret == peek_len &&
			   memcmp(recv_buf, peek_buf, peek_len) == 0);

	ASSERT_SUCC(close(fd));
}
