// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <arpa/inet.h>
#include <net/if.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

#define LOCAL_ADDR "127.0.0.1"
#define BROADCAST_ADDR "127.255.255.255"

#define PAYLOAD "abcdef"
#define PAYLOAD_LEN 6

static int sender;
static int receiver;
static int broadcast_receiver;
static struct sockaddr_in receiver_addr;
static struct sockaddr_in broadcast_receiver_addr;
static unsigned int lo_ifindex;

union control_buf {
	char buf[CMSG_SPACE(sizeof(struct in_pktinfo))];
	struct cmsghdr align;
};

static int bind_receiver(const char *ip, struct sockaddr_in *addr)
{
	socklen_t addr_len = sizeof(*addr);
	int fd = CHECK(socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0));

	addr->sin_family = AF_INET;
	CHECK_WITH(inet_aton(ip, &addr->sin_addr), _ret == 1);
	CHECK(bind(fd, (struct sockaddr *)addr, addr_len));
	CHECK(getsockname(fd, (struct sockaddr *)addr, &addr_len));

	return fd;
}

static ssize_t send_to(const struct sockaddr_in *addr)
{
	return sendto(sender, PAYLOAD, PAYLOAD_LEN, 0,
		      (const struct sockaddr *)addr, sizeof(*addr));
}

static ssize_t recv_with_control(int fd, struct msghdr *msg, void *control,
				 size_t control_len, int flags)
{
	static char payload[PAYLOAD_LEN];
	static struct iovec iov = { .iov_base = payload,
				    .iov_len = sizeof(payload) };

	*msg = (struct msghdr){ .msg_iov = &iov,
				.msg_iovlen = 1,
				.msg_control = control,
				.msg_controllen = control_len };
	return recvmsg(fd, msg, flags);
}

static int has_pktinfo(struct msghdr *msg, const char *spec_dst,
		       const char *addr)
{
	struct cmsghdr *cmsg = CMSG_FIRSTHDR(msg);
	struct in_pktinfo info;

	if (cmsg == NULL || cmsg->cmsg_level != IPPROTO_IP ||
	    cmsg->cmsg_type != IP_PKTINFO ||
	    cmsg->cmsg_len != CMSG_LEN(sizeof(info)) ||
	    CMSG_NXTHDR(msg, cmsg) != NULL)
		return 0;

	memcpy(&info, CMSG_DATA(cmsg), sizeof(info));
	return info.ipi_ifindex == (int)lo_ifindex &&
	       info.ipi_spec_dst.s_addr == inet_addr(spec_dst) &&
	       info.ipi_addr.s_addr == inet_addr(addr);
}

FN_SETUP(sockets)
{
	int on = 1;

	lo_ifindex = CHECK_WITH(if_nametoindex("lo"), _ret != 0);
	sender = CHECK(socket(AF_INET, SOCK_DGRAM, 0));
	CHECK(setsockopt(sender, SOL_SOCKET, SO_BROADCAST, &on, sizeof(on)));
	receiver = bind_receiver(LOCAL_ADDR, &receiver_addr);
	broadcast_receiver =
		bind_receiver(BROADCAST_ADDR, &broadcast_receiver_addr);
}
END_SETUP()

FN_TEST(disabled_by_default)
{
	union control_buf control;
	struct msghdr msg;

	TEST_RES(send_to(&receiver_addr), _ret == PAYLOAD_LEN);
	TEST_RES(recv_with_control(receiver, &msg, &control, sizeof(control),
				   0),
		 _ret == PAYLOAD_LEN && msg.msg_controllen == 0 &&
			 msg.msg_flags == 0);
}
END_TEST()

FN_TEST(unicast)
{
	union control_buf control;
	struct msghdr msg;
	int on = 1;

	TEST_SUCC(
		setsockopt(receiver, IPPROTO_IP, IP_PKTINFO, &on, sizeof(on)));
	TEST_RES(send_to(&receiver_addr), _ret == PAYLOAD_LEN);

	TEST_RES(recv_with_control(receiver, &msg, &control, sizeof(control),
				   MSG_PEEK),
		 _ret == PAYLOAD_LEN && msg.msg_flags == 0 &&
			 has_pktinfo(&msg, LOCAL_ADDR, LOCAL_ADDR));
	TEST_RES(recv_with_control(receiver, &msg, &control, sizeof(control),
				   0),
		 _ret == PAYLOAD_LEN && msg.msg_flags == 0 &&
			 has_pktinfo(&msg, LOCAL_ADDR, LOCAL_ADDR));
}
END_TEST()

FN_TEST(broadcast)
{
	union control_buf control;
	struct msghdr msg;
	int on = 1;

	TEST_SUCC(setsockopt(broadcast_receiver, IPPROTO_IP, IP_PKTINFO, &on,
			     sizeof(on)));
	TEST_RES(send_to(&broadcast_receiver_addr), _ret == PAYLOAD_LEN);

	// `ipi_spec_dst` is the local address, not the broadcast address.
	TEST_RES(recv_with_control(broadcast_receiver, &msg, &control,
				   sizeof(control), 0),
		 _ret == PAYLOAD_LEN && msg.msg_flags == 0 &&
			 has_pktinfo(&msg, LOCAL_ADDR, BROADCAST_ADDR));
}
END_TEST()

FN_TEST(truncated_control)
{
	union control_buf control;
	struct msghdr msg;

	// The buffer has room for the header and only a part of the payload.
	TEST_RES(send_to(&receiver_addr), _ret == PAYLOAD_LEN);
	TEST_RES(recv_with_control(receiver, &msg, &control, CMSG_LEN(4), 0),
		 _ret == PAYLOAD_LEN && msg.msg_flags == MSG_CTRUNC &&
			 msg.msg_controllen == CMSG_LEN(4) &&
			 control.align.cmsg_len == CMSG_LEN(4));

	TEST_RES(send_to(&receiver_addr), _ret == PAYLOAD_LEN);
	TEST_RES(recv_with_control(receiver, &msg, NULL, 0, 0),
		 _ret == PAYLOAD_LEN && msg.msg_flags == MSG_CTRUNC &&
			 msg.msg_controllen == 0);
}
END_TEST()

FN_TEST(disabled_again)
{
	union control_buf control;
	struct msghdr msg;
	int off = 0;

	// The option is checked when the packet is received by the user.
	TEST_RES(send_to(&receiver_addr), _ret == PAYLOAD_LEN);
	TEST_SUCC(setsockopt(receiver, IPPROTO_IP, IP_PKTINFO, &off,
			     sizeof(off)));
	TEST_RES(recv_with_control(receiver, &msg, &control, sizeof(control),
				   0),
		 _ret == PAYLOAD_LEN && msg.msg_controllen == 0 &&
			 msg.msg_flags == 0);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(close(sender));
	CHECK(close(receiver));
	CHECK(close(broadcast_receiver));
}
END_SETUP()
