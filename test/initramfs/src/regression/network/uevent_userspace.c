// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <linux/netlink.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#include "../common/test.h"

#define GROUP_LOW 2U
#define GROUP_HIGH 4U

static const char payload[] = "uevent";
static const char bulk_payload[4097] = "uevent";

static int create_uevent_socket_and_join_groups(unsigned int groups)
{
	struct sockaddr_nl addr = { .nl_family = AF_NETLINK,
				    .nl_groups = groups };
	const struct timeval recv_timeout = { .tv_sec = 2 };
	int fd = socket(AF_NETLINK, SOCK_RAW, NETLINK_KOBJECT_UEVENT);

	if (fd < 0)
		return -1;
	if (bind(fd, (const struct sockaddr *)&addr, sizeof(addr)) < 0 ||
	    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &recv_timeout,
		       sizeof(recv_timeout)) < 0) {
		close(fd);
		return -1;
	}
	return fd;
}

static unsigned int port_of(int fd)
{
	struct sockaddr_nl addr;
	socklen_t len = sizeof(addr);

	if (getsockname(fd, (struct sockaddr *)&addr, &len) < 0)
		return 0;
	return addr.nl_pid;
}

static int connect_to(int fd, unsigned int port, unsigned int groups)
{
	struct sockaddr_nl addr = { .nl_family = AF_NETLINK,
				    .nl_pid = port,
				    .nl_groups = groups };

	return connect(fd, (const struct sockaddr *)&addr, sizeof(addr));
}

static ssize_t send_msg(int fd, const void *buf, size_t len, int flags,
			unsigned int port, unsigned int groups)
{
	struct sockaddr_nl addr = { .nl_family = AF_NETLINK,
				    .nl_pid = port,
				    .nl_groups = groups };

	return sendto(fd, buf, len, flags, (const struct sockaddr *)&addr,
		      sizeof(addr));
}

static bool recv_payload(int fd, unsigned int port, unsigned int groups)
{
	struct sockaddr_nl addr;
	socklen_t len = sizeof(addr);
	char buf[sizeof(payload) + 1];

	return recvfrom(fd, buf, sizeof(buf), 0, (struct sockaddr *)&addr,
			&len) == (ssize_t)sizeof(payload) &&
	       len == sizeof(addr) && addr.nl_pid == port &&
	       addr.nl_groups == groups &&
	       memcmp(buf, payload, sizeof(payload)) == 0;
}

static ssize_t fill_queue(int fd, int dst, unsigned int port,
			  unsigned int groups)
{
	int rcvbuf = 0;
	socklen_t len = sizeof(rcvbuf);
	ssize_t ret = 0;

	if (getsockopt(dst, SOL_SOCKET, SO_RCVBUF, &rcvbuf, &len) < 0)
		return -1;

	int attempts = rcvbuf / (int)sizeof(bulk_payload) + 2;
	for (int i = 0; i < attempts; i++) {
		ret = send_msg(fd, bulk_payload, sizeof(bulk_payload),
			       MSG_DONTWAIT, port, groups);
		if (ret != (ssize_t)sizeof(bulk_payload))
			break;
	}
	return ret;
}

FN_TEST(unicast)
{
	char buf[sizeof(bulk_payload) + 1];
	int sender = ASSERT_SUCC(create_uevent_socket_and_join_groups(0));
	int receiver = ASSERT_SUCC(create_uevent_socket_and_join_groups(0));
	int other = ASSERT_SUCC(create_uevent_socket_and_join_groups(0));
	unsigned int sender_port = ASSERT_RES(port_of(sender), _ret != 0);
	unsigned int receiver_port = ASSERT_RES(port_of(receiver), _ret != 0);
	unsigned int other_port = ASSERT_RES(port_of(other), _ret != 0);

	ASSERT_SUCC(send_msg(sender, payload, sizeof(payload), 0, receiver_port,
			     0));
	ASSERT_RES(recv_payload(receiver, sender_port, 0), _ret);

	ASSERT_SUCC(connect_to(receiver, sender_port, 0));
	ASSERT_SUCC(send(receiver, payload, sizeof(payload), 0));
	ASSERT_RES(recv_payload(sender, receiver_port, 0), _ret);
	ASSERT_SUCC(send_msg(sender, payload, sizeof(payload), 0, receiver_port,
			     0));
	ASSERT_RES(recv_payload(receiver, sender_port, 0), _ret);

	ASSERT_SUCC(close(other));
	ASSERT_ERRNO(send_msg(sender, payload, sizeof(payload), 0, other_port,
			      0),
		     ECONNREFUSED);

	int sndbuf = 0;
	socklen_t sndbuf_len = sizeof(sndbuf);
	ASSERT_RES(getsockopt(sender, SOL_SOCKET, SO_SNDBUF, &sndbuf,
			      &sndbuf_len),
		   _ret == 0 && sndbuf > 0);
	size_t len = (size_t)sndbuf + 1;
	char *oversized = ASSERT_RES(calloc(len, 1), _ret != NULL);
	if (oversized) {
		ASSERT_ERRNO(send_msg(sender, oversized, len, 0, receiver_port,
				      0),
			     EMSGSIZE);
		free(oversized);
	}

	ASSERT_ERRNO(fill_queue(sender, receiver, receiver_port, 0), EAGAIN);
	ASSERT_RES(recv(receiver, buf, sizeof(buf), 0),
		   _ret == (ssize_t)sizeof(bulk_payload) &&
			   memcmp(buf, bulk_payload, sizeof(bulk_payload)) ==
				   0);
	while (recv(receiver, buf, sizeof(buf), MSG_DONTWAIT) > 0)
		;

	ASSERT_SUCC(connect_to(receiver, 0, 0));
	ASSERT_RES(send_msg(sender, payload, sizeof(payload), 0, 0, 0),
		   _ret == (ssize_t)sizeof(payload));
	ASSERT_ERRNO(recv(receiver, buf, sizeof(buf), MSG_DONTWAIT), EAGAIN);
	ASSERT_SUCC(close(receiver));
	ASSERT_SUCC(close(sender));
}

FN_TEST(multicast)
{
	char byte;
	int sender =
		ASSERT_SUCC(create_uevent_socket_and_join_groups(GROUP_LOW));
	int low = ASSERT_SUCC(create_uevent_socket_and_join_groups(GROUP_LOW));
	int high =
		ASSERT_SUCC(create_uevent_socket_and_join_groups(GROUP_HIGH));
	unsigned int sender_port = ASSERT_RES(port_of(sender), _ret != 0);
	unsigned int low_port = ASSERT_RES(port_of(low), _ret != 0);

	ASSERT_SUCC(
		send_msg(sender, payload, sizeof(payload), 0, 0, GROUP_LOW));
	ASSERT_RES(recv_payload(low, sender_port, GROUP_LOW), _ret);
	ASSERT_ERRNO(recv(sender, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);
	ASSERT_ERRNO(recv(high, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);

	ASSERT_SUCC(send_msg(sender, payload, sizeof(payload), 0, low_port,
			     GROUP_LOW));
	ASSERT_RES(recv_payload(low, sender_port, GROUP_LOW), _ret);
	ASSERT_ERRNO(recv(low, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);

	ASSERT_SUCC(send_msg(sender, payload, sizeof(payload), 0, 0,
			     GROUP_LOW | GROUP_HIGH));
	ASSERT_RES(recv_payload(low, sender_port, GROUP_LOW), _ret);
	ASSERT_ERRNO(recv(high, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);

	ASSERT_RES(fill_queue(sender, low, 0, GROUP_LOW),
		   _ret == (ssize_t)sizeof(bulk_payload));
	ASSERT_ERRNO(recv(low, &byte, sizeof(byte), MSG_DONTWAIT), ENOBUFS);
	ASSERT_SUCC(close(high));
	ASSERT_SUCC(close(low));
	ASSERT_SUCC(close(sender));
}
