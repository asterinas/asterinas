// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <linux/netlink.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/wait.h>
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
	int sender = TEST_SUCC(create_uevent_socket_and_join_groups(0));
	int receiver = TEST_SUCC(create_uevent_socket_and_join_groups(0));
	int other = TEST_SUCC(create_uevent_socket_and_join_groups(0));
	unsigned int sender_port = TEST_RES(port_of(sender), _ret != 0);
	unsigned int receiver_port = TEST_RES(port_of(receiver), _ret != 0);
	unsigned int other_port = TEST_RES(port_of(other), _ret != 0);

	TEST_SUCC(send_msg(sender, payload, sizeof(payload), 0, receiver_port,
			   0));
	TEST_RES(recv_payload(receiver, sender_port, 0), _ret);

	TEST_SUCC(connect_to(receiver, sender_port, 0));
	TEST_SUCC(send(receiver, payload, sizeof(payload), 0));
	TEST_RES(recv_payload(sender, receiver_port, 0), _ret);
	TEST_SUCC(send_msg(sender, payload, sizeof(payload), 0, receiver_port,
			   0));
	TEST_RES(recv_payload(receiver, sender_port, 0), _ret);

	TEST_SUCC(close(other));
	TEST_ERRNO(send_msg(sender, payload, sizeof(payload), 0, other_port, 0),
		   ECONNREFUSED);

	int sndbuf = 0;
	socklen_t sndbuf_len = sizeof(sndbuf);
	TEST_RES(getsockopt(sender, SOL_SOCKET, SO_SNDBUF, &sndbuf,
			    &sndbuf_len),
		 _ret == 0 && sndbuf > 0);
	size_t len = (size_t)sndbuf + 1;
	char *oversized = TEST_RES(calloc(len, 1), _ret != NULL);
	if (oversized) {
		TEST_ERRNO(send_msg(sender, oversized, len, 0, receiver_port,
				    0),
			   EMSGSIZE);
		free(oversized);
	}

	TEST_ERRNO(fill_queue(sender, receiver, receiver_port, 0), EAGAIN);
	TEST_RES(recv(receiver, buf, sizeof(buf), 0),
		 _ret == (ssize_t)sizeof(bulk_payload) &&
			 memcmp(buf, bulk_payload, sizeof(bulk_payload)) == 0);
	while (recv(receiver, buf, sizeof(buf), MSG_DONTWAIT) > 0)
		;

	TEST_SUCC(connect_to(receiver, 0, 0));
	TEST_RES(send_msg(sender, payload, sizeof(payload), 0, 0, 0),
		 _ret == (ssize_t)sizeof(payload));
	TEST_ERRNO(recv(receiver, buf, sizeof(buf), MSG_DONTWAIT), EAGAIN);
	TEST_SUCC(close(receiver));
	TEST_SUCC(close(sender));
}
END_TEST()

FN_TEST(multicast)
{
	char byte;
	int sender = TEST_SUCC(create_uevent_socket_and_join_groups(GROUP_LOW));
	int low = TEST_SUCC(create_uevent_socket_and_join_groups(GROUP_LOW));
	int high = TEST_SUCC(create_uevent_socket_and_join_groups(GROUP_HIGH));
	unsigned int sender_port = TEST_RES(port_of(sender), _ret != 0);
	unsigned int low_port = TEST_RES(port_of(low), _ret != 0);

	TEST_SUCC(send_msg(sender, payload, sizeof(payload), 0, 0, GROUP_LOW));
	TEST_RES(recv_payload(low, sender_port, GROUP_LOW), _ret);
	TEST_ERRNO(recv(sender, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);
	TEST_ERRNO(recv(high, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);

	TEST_SUCC(send_msg(sender, payload, sizeof(payload), 0, low_port,
			   GROUP_LOW));
	TEST_RES(recv_payload(low, sender_port, GROUP_LOW), _ret);
	TEST_ERRNO(recv(low, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);

	TEST_SUCC(send_msg(sender, payload, sizeof(payload), 0, 0,
			   GROUP_LOW | GROUP_HIGH));
	TEST_RES(recv_payload(low, sender_port, GROUP_LOW), _ret);
	TEST_ERRNO(recv(high, &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);

	TEST_RES(fill_queue(sender, low, 0, GROUP_LOW),
		 _ret == (ssize_t)sizeof(bulk_payload));
	TEST_ERRNO(recv(low, &byte, sizeof(byte), MSG_DONTWAIT), ENOBUFS);
	TEST_SUCC(close(high));
	TEST_SUCC(close(low));
	TEST_SUCC(close(sender));
}
END_TEST()

FN_TEST(passcred)
{
	static char unicast[] = "unicast";
	static char multicast[] = "multicast";
	int receiver =
		TEST_SUCC(create_uevent_socket_and_join_groups(GROUP_LOW));

	int passcred = -1;
	socklen_t optlen = sizeof(passcred);
	TEST_RES(getsockopt(receiver, SOL_SOCKET, SO_PASSCRED, &passcred,
			    &optlen),
		 _ret == 0 && optlen == sizeof(passcred) && passcred == 0);

	unsigned int port = TEST_RES(port_of(receiver), _ret != 0);
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		if (setregid(2000, 0) < 0 || setreuid(1000, 0) < 0)
			_exit(1);
		int sender = create_uevent_socket_and_join_groups(0);
		if (sender < 0)
			_exit(2);
		if (send_msg(sender, unicast, sizeof(unicast), 0, port, 0) !=
		    sizeof(unicast))
			_exit(3);
		if (send_msg(sender, multicast, sizeof(multicast), 0, 0,
			     GROUP_LOW) != sizeof(multicast))
			_exit(4);
		_exit(close(sender) == 0 ? 0 : 5);
	}
	int status;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	passcred = 1;
	TEST_SUCC(setsockopt(receiver, SOL_SOCKET, SO_PASSCRED, &passcred,
			     sizeof(passcred)));

	union {
		struct cmsghdr align;
		char bytes[2 * CMSG_SPACE(sizeof(struct ucred))];
	} ancillary;
	for (unsigned int i = 0; i < 2; i++) {
		const char *expected = i ? multicast : unicast;
		size_t length = i ? sizeof(multicast) : sizeof(unicast);
		char buffer[sizeof(multicast)];
		struct sockaddr_nl source = { 0 };
		struct iovec iov = { .iov_base = buffer,
				     .iov_len = sizeof(buffer) };
		struct msghdr message = {
			.msg_name = &source,
			.msg_namelen = sizeof(source),
			.msg_iov = &iov,
			.msg_iovlen = 1,
			.msg_control = ancillary.bytes,
			.msg_controllen = sizeof(ancillary.bytes),
		};
		memset(ancillary.bytes, 0, sizeof(ancillary.bytes));

		struct cmsghdr *cmsg;
		struct ucred cred;
		TEST_RES(recvmsg(receiver, &message, 0),
			 _ret == (ssize_t)length &&
				 memcmp(buffer, expected, length) == 0 &&
				 message.msg_namelen == sizeof(source) &&
				 source.nl_family == AF_NETLINK &&
				 source.nl_groups == (i ? GROUP_LOW : 0) &&
				 !(message.msg_flags &
				   (MSG_TRUNC | MSG_CTRUNC)) &&
				 (cmsg = CMSG_FIRSTHDR(&message)) &&
				 cmsg->cmsg_level == SOL_SOCKET &&
				 cmsg->cmsg_type == SCM_CREDENTIALS &&
				 cmsg->cmsg_len == CMSG_LEN(sizeof(cred)) &&
				 cmsg->cmsg_len <= message.msg_controllen &&
				 !CMSG_NXTHDR(&message, cmsg) &&
				 (memcpy(&cred, CMSG_DATA(cmsg), sizeof(cred)),
				  cred.pid == child && cred.uid == 1000 &&
					  cred.gid == 2000));
	}

	TEST_SUCC(close(receiver));
}
END_TEST()
