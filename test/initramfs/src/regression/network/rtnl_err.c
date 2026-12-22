// SPDX-License-Identifier: MPL-2.0

#include <netlink/netlink.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

static struct sockaddr_nl sk_addr = { .nl_family = AF_NETLINK };

#define C_PORT 1001
#define S_PORT 1002

static int sk_unbound;
static int sk_bound;
static int sk_connected;

FN_BEFORE_ALL(setup)
{
	sk_unbound = ASSERT_SUCC(
		socket(PF_NETLINK, SOCK_DGRAM | SOCK_NONBLOCK, NETLINK_ROUTE));

	sk_bound = ASSERT_SUCC(
		socket(PF_NETLINK, SOCK_DGRAM | SOCK_NONBLOCK, NETLINK_ROUTE));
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

FN_TEST(socket_type)
{
	int type = -1;
	socklen_t type_len = sizeof(type);

	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_TYPE, &type,
			      &type_len),
		   type == SOCK_DGRAM && type_len == sizeof(type));

	int sk_raw = ASSERT_SUCC(
		socket(PF_NETLINK, SOCK_RAW | SOCK_NONBLOCK, NETLINK_ROUTE));
	ASSERT_RES(getsockopt(sk_raw, SOL_SOCKET, SO_TYPE, &type, &type_len),
		   type == SOCK_RAW && type_len == sizeof(type));
	ASSERT_SUCC(close(sk_raw));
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
