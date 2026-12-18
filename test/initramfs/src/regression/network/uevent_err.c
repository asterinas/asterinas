// SPDX-License-Identifier: MPL-2.0

#include <netlink/netlink.h>
#include <unistd.h>
#include <sys/socket.h>

#include "../common/test.h"

static struct sockaddr_nl sk_addr = { .nl_family = AF_NETLINK };

#define C_PORT 1001
#define S_PORT 1002

static int sk_unbound;
static int sk_bound;
static int sk_connected;

FN_BEFORE_ALL(setup)
{
	sk_unbound = ASSERT_SUCC(socket(PF_NETLINK, SOCK_DGRAM | SOCK_NONBLOCK,
					NETLINK_KOBJECT_UEVENT));

	sk_bound = ASSERT_SUCC(socket(PF_NETLINK, SOCK_DGRAM | SOCK_NONBLOCK,
				      NETLINK_KOBJECT_UEVENT));
	sk_addr.nl_pid = C_PORT;
	ASSERT_SUCC(
		bind(sk_bound, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	sk_connected = ASSERT_SUCC(
		socket(PF_NETLINK, SOCK_DGRAM | SOCK_NONBLOCK, NETLINK_ROUTE));
	sk_addr.nl_pid = S_PORT;
	ASSERT_SUCC(connect(sk_connected, (struct sockaddr *)&sk_addr,
			    sizeof(sk_addr)));
}

FN_TEST(getsockname)
{
	struct sockaddr_nl saddr = { .nl_pid = 0xbeef };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = 0;

	ASSERT_RES(getsockname(sk_unbound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.nl_pid == 0xbeef);

	ASSERT_RES(getsockname(sk_unbound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.nl_pid == 0);

	ASSERT_RES(getsockname(sk_bound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.nl_pid == C_PORT);

	ASSERT_RES(getsockname(sk_connected, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.nl_pid != C_PORT);
}

FN_TEST(getpeername)
{
	struct sockaddr_nl saddr = { .nl_pid = 0xbeef };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);

	ASSERT_RES(getpeername(sk_unbound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.nl_pid == 0);

	ASSERT_RES(getpeername(sk_bound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.nl_pid == 0);

	ASSERT_RES(getpeername(sk_connected, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.nl_pid == S_PORT);
}

FN_TEST(send)
{
	char buf[1] = { 'z' };

	ASSERT_SUCC(send(sk_bound, buf, 1, 0));
	ASSERT_ERRNO(send(sk_bound, buf, 0, 0), ENODATA);
	ASSERT_SUCC(write(sk_bound, buf, 1));
	ASSERT_ERRNO(write(sk_bound, buf, 0), ENODATA);

	ASSERT_ERRNO(send(sk_connected, buf, 1, 0), ECONNREFUSED);
	ASSERT_ERRNO(send(sk_connected, buf, 0, 0), ENODATA);
	ASSERT_ERRNO(write(sk_connected, buf, 1), ECONNREFUSED);
	ASSERT_ERRNO(write(sk_connected, buf, 0), ENODATA);
}

FN_TEST(recv)
{
	char buf[1] = { 'z' };

	ASSERT_ERRNO(recv(sk_unbound, buf, 1, 0), EAGAIN);
	ASSERT_ERRNO(recv(sk_unbound, buf, 0, 0), EAGAIN);
	ASSERT_ERRNO(read(sk_unbound, buf, 1), EAGAIN);
	ASSERT_SUCC(read(sk_unbound, buf, 0));

	ASSERT_ERRNO(recv(sk_bound, buf, 1, 0), EAGAIN);
	ASSERT_ERRNO(recv(sk_bound, buf, 0, 0), EAGAIN);
	ASSERT_ERRNO(read(sk_bound, buf, 1), EAGAIN);
	ASSERT_SUCC(read(sk_bound, buf, 0));

	ASSERT_ERRNO(recv(sk_connected, buf, 1, 0), EAGAIN);
	ASSERT_ERRNO(recv(sk_connected, buf, 0, 0), EAGAIN);
	ASSERT_ERRNO(read(sk_connected, buf, 1), EAGAIN);
	ASSERT_SUCC(read(sk_connected, buf, 0));
}

FN_TEST(bind)
{
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	ASSERT_ERRNO(bind(sk_unbound, psaddr, addrlen - 1), EINVAL);

	ASSERT_ERRNO(bind(sk_bound, psaddr, addrlen), EINVAL);

	ASSERT_ERRNO(bind(sk_connected, psaddr, addrlen), EINVAL);
}

FN_TEST(listen)
{
	ASSERT_ERRNO(listen(sk_unbound, 2), EOPNOTSUPP);

	ASSERT_ERRNO(listen(sk_bound, 2), EOPNOTSUPP);

	ASSERT_ERRNO(listen(sk_connected, 2), EOPNOTSUPP);
}

FN_TEST(accept)
{
	struct sockaddr_nl saddr;
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);

	ASSERT_ERRNO(accept(sk_unbound, psaddr, &addrlen), EOPNOTSUPP);

	ASSERT_ERRNO(accept(sk_bound, psaddr, &addrlen), EOPNOTSUPP);

	ASSERT_ERRNO(accept(sk_connected, psaddr, &addrlen), EOPNOTSUPP);
}

FN_TEST(poll)
{
	struct pollfd pfd = { .events = POLLIN | POLLOUT };

	pfd.fd = sk_unbound;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);

	pfd.fd = sk_bound;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);

	pfd.fd = sk_connected;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);
}

FN_TEST(connect)
{
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	ASSERT_SUCC(connect(sk_connected, psaddr, addrlen));
}

FN_TEST(bind_to_group)
{
	struct sockaddr_nl saddr = { .nl_family = AF_NETLINK };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);
	int port = 1003;

	int sk_new = ASSERT_SUCC(socket(PF_NETLINK, SOCK_DGRAM | SOCK_NONBLOCK,
					NETLINK_KOBJECT_UEVENT));

	saddr.nl_pid = port;
	saddr.nl_groups = 0x1111;
	ASSERT_SUCC(bind(sk_new, psaddr, addrlen));
	ASSERT_RES(getsockname(sk_new, psaddr, &addrlen),
		   saddr.nl_pid == port && saddr.nl_groups == 0x1111);

	saddr.nl_groups = 0x111100;
	ASSERT_SUCC(bind(sk_new, psaddr, addrlen));
	ASSERT_RES(getsockname(sk_new, psaddr, &addrlen),
		   saddr.nl_pid == port && saddr.nl_groups == 0x111100);

	saddr.nl_groups = -1;
	ASSERT_SUCC(bind(sk_new, psaddr, addrlen));
	ASSERT_RES(getsockname(sk_new, psaddr, &addrlen),
		   saddr.nl_pid == port && saddr.nl_groups == 0xffffffff);

	saddr.nl_pid = 2003;
	ASSERT_ERRNO(bind(sk_new, psaddr, addrlen), EINVAL);

	ASSERT_SUCC(close(sk_new));
}

FN_TEST(add_and_drop_membership)
{
	struct sockaddr_nl saddr = { .nl_family = AF_NETLINK,
				     .nl_pid = 0xbeef,
				     .nl_groups = 0xbeef };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);
	int port = 1004;

	int sk_new = ASSERT_SUCC(socket(PF_NETLINK, SOCK_DGRAM | SOCK_NONBLOCK,
					NETLINK_KOBJECT_UEVENT));

	int group = 1;
	ASSERT_SUCC(setsockopt(sk_new, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP,
			       &group, sizeof(group)));
	ASSERT_RES(getsockname(sk_new, psaddr, &addrlen),
		   saddr.nl_pid == 0 && saddr.nl_groups == 1);

	char buf[1] = { 'z' };
	ASSERT_ERRNO(recv(sk_new, buf, 1, 0), EAGAIN);

	saddr.nl_pid = port;
	ASSERT_SUCC(bind(sk_new, psaddr, addrlen));
	ASSERT_RES(getsockname(sk_new, psaddr, &addrlen),
		   saddr.nl_pid == port && saddr.nl_groups == 1);

	ASSERT_SUCC(setsockopt(sk_new, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP,
			       &group, sizeof(group)));
	ASSERT_RES(getsockname(sk_new, psaddr, &addrlen),
		   saddr.nl_pid == port && saddr.nl_groups == group);

	ASSERT_SUCC(setsockopt(sk_new, SOL_NETLINK, NETLINK_DROP_MEMBERSHIP,
			       &group, sizeof(group)));
	ASSERT_RES(getsockname(sk_new, psaddr, &addrlen),
		   saddr.nl_pid == port && saddr.nl_groups == 0);

	group = 2;
	ASSERT_SUCC(setsockopt(sk_new, SOL_NETLINK, NETLINK_DROP_MEMBERSHIP,
			       &group, sizeof(group)));

	ASSERT_SUCC(close(sk_new));
}

FN_TEST(getsockopt_membership)
{
	int group;
	socklen_t group_size = sizeof(group);

	ASSERT_ERRNO(getsockopt(sk_unbound, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP,
				&group, &group_size),
		     ENOPROTOOPT);
	ASSERT_ERRNO(getsockopt(sk_unbound, SOL_NETLINK,
				NETLINK_DROP_MEMBERSHIP, &group, &group_size),
		     ENOPROTOOPT);

	ASSERT_ERRNO(getsockopt(sk_bound, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP,
				&group, &group_size),
		     ENOPROTOOPT);
	ASSERT_ERRNO(getsockopt(sk_bound, SOL_NETLINK, NETLINK_DROP_MEMBERSHIP,
				&group, &group_size),
		     ENOPROTOOPT);

	ASSERT_ERRNO(getsockopt(sk_connected, SOL_NETLINK,
				NETLINK_ADD_MEMBERSHIP, &group, &group_size),
		     ENOPROTOOPT);
	ASSERT_ERRNO(getsockopt(sk_connected, SOL_NETLINK,
				NETLINK_DROP_MEMBERSHIP, &group, &group_size),
		     ENOPROTOOPT);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sk_unbound));
	ASSERT_SUCC(close(sk_bound));
	ASSERT_SUCC(close(sk_connected));
}
