// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

static int sockfd;

FN_SETUP(setup)
{
	sockfd = CHECK(socket(PF_INET, SOCK_STREAM, 0));
}
END_SETUP()

FN_TEST(bad_sockfd_accept)
{
	TEST_ERRNO(accept4(-1, NULL, NULL, 0xdeadbeef), EBADF);
	TEST_ERRNO(accept4(sockfd, NULL, NULL, 0xdeadbeef), EINVAL);
}
END_TEST()

FN_TEST(bad_sockfd_bind)
{
	TEST_ERRNO(bind(-1, (const struct sockaddr *)0x1, 16), EBADF);
	TEST_ERRNO(bind(sockfd, (const struct sockaddr *)0x1, 16), EFAULT);
}
END_TEST()

FN_TEST(bad_sockfd_connect)
{
	TEST_ERRNO(connect(-1, (const struct sockaddr *)0x1, 16), EBADF);
	TEST_ERRNO(connect(sockfd, (const struct sockaddr *)0x1, 16), EFAULT);
}
END_TEST()

FN_TEST(bad_sockfd_getsockopt)
{
	int v = 0;
	socklen_t l = sizeof(v);

	TEST_ERRNO(getsockopt(-1, 0xdeadbeef, SO_TYPE, &v, &l), EBADF);
	TEST_ERRNO(getsockopt(sockfd, 0xdeadbeef, SO_TYPE, &v, &l), EOPNOTSUPP);
}
END_TEST()

FN_TEST(bad_sockfd_setsockopt)
{
	int v = 1;

	TEST_ERRNO(setsockopt(-1, 0xdeadbeef, SO_REUSEADDR, &v, sizeof(v)),
		   EBADF);
	// FIXME: Asterinas reports EOPNOTSUPP for invalid socket levels in
	// both getsockopt() and setsockopt(). Linux checks socket levels in
	// protocol-defined callbacks. See:
	// <https://elixir.bootlin.com/linux/v7.4/source/net/ipv4/ip_sockglue.c#L1515-L1516> and
	// <https://elixir.bootlin.com/linux/v7.4/source/net/ipv4/ip_sockglue.c#L1414-L1415>.
#ifdef __asterinas__
	TEST_ERRNO(setsockopt(sockfd, 0xdeadbeef, SO_REUSEADDR, &v, sizeof(v)),
		   EOPNOTSUPP);
#else
	TEST_ERRNO(setsockopt(sockfd, 0xdeadbeef, SO_REUSEADDR, &v, sizeof(v)),
		   ENOPROTOOPT);
#endif
}
END_TEST()

FN_TEST(bad_sockfd_shutdown)
{
	TEST_ERRNO(shutdown(-1, 99), EBADF);
	TEST_ERRNO(shutdown(sockfd, 99), EINVAL);
}
END_TEST()

FN_TEST(bad_sockfd_send)
{
	TEST_ERRNO(sendto(-1, "", 1, 0, (const struct sockaddr *)1, 16), EBADF);
	TEST_ERRNO(sendto(sockfd, "", 1, 0, (const struct sockaddr *)1, 16),
		   EFAULT);

	TEST_ERRNO(sendmsg(-1, (const struct msghdr *)1, 0), EBADF);
	TEST_ERRNO(sendmsg(sockfd, (const struct msghdr *)1, 0), EFAULT);

	TEST_ERRNO(sendmmsg(-1, (struct mmsghdr *)1, 1, 0), EBADF);
	TEST_ERRNO(sendmmsg(sockfd, (struct mmsghdr *)1, 1, 0), EFAULT);
}
END_TEST()

FN_TEST(bad_sockfd_recv)
{
	// Skip recvfrom() because it cannot write the address before a successful receive.

	TEST_ERRNO(recvmsg(-1, (struct msghdr *)1, 0), EBADF);
	TEST_ERRNO(recvmsg(sockfd, (struct msghdr *)1, 0), EFAULT);

	// FIXME: Implement the recvmmsg() system call.
#ifdef __asterinas__
	TEST_ERRNO(recvmmsg(-1, (struct mmsghdr *)1, 1, 0, NULL), ENOSYS);
	TEST_ERRNO(recvmmsg(sockfd, (struct mmsghdr *)1, 1, 0, NULL), ENOSYS);
#else
	TEST_ERRNO(recvmmsg(-1, (struct mmsghdr *)1, 1, 0, NULL), EBADF);
	TEST_ERRNO(recvmmsg(sockfd, (struct mmsghdr *)1, 1, 0, NULL), EFAULT);
#endif
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(close(sockfd));
}
END_SETUP()
