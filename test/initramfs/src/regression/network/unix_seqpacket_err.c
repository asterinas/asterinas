// SPDX-License-Identifier: MPL-2.0

#define SOCK_TYPE SOCK_SEQPACKET
#include "unix_streamlike_prologue.h"

FN_TEST(sendto)
{
	char buf[1] = { 'z' };

	ASSERT_ERRNO(sendto(sk_unbound, buf, 1, 0, &LISTEN_ADDR,
			    LISTEN_ADDRLEN),
		     ENOTCONN);
	ASSERT_ERRNO(sendto(sk_bound, buf, 1, 0, &LISTEN_ADDR2,
			    LISTEN_ADDRLEN2),
		     ENOTCONN);
	ASSERT_ERRNO(sendto(sk_listen, buf, 1, 0, &BOUND_ADDR, BOUND_ADDRLEN),
		     ENOTCONN);
}

FN_TEST(send_recv_trunc)
{
	int fildes[2];
	char buf[1];

	ASSERT_SUCC(
		socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK, 0, fildes));

	ASSERT_SUCC(send(fildes[0], "abc", 3, 0));
	ASSERT_SUCC(send(fildes[0], "def", 3, 0));
	ASSERT_SUCC(send(fildes[0], "hij", 3, 0));

	ASSERT_RES(recv(fildes[1], buf, 1, 0), _ret == 1 && buf[0] == 'a');
	ASSERT_RES(recv(fildes[1], buf, 0, 0), _ret == 0);
	ASSERT_RES(recv(fildes[1], buf, 1, 0), _ret == 1 && buf[0] == 'h');

	ASSERT_SUCC(close(fildes[0]));
	ASSERT_SUCC(close(fildes[1]));
}

FN_TEST(send_recv_zero)
{
	int fildes[2];
	char buf[1];

	ASSERT_SUCC(
		socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK, 0, fildes));

	buf[0] = 'a';
	ASSERT_SUCC(send(fildes[0], buf, 1, 0));
	buf[0] = 'b';
	ASSERT_SUCC(send(fildes[0], buf, 0, 0));
	buf[0] = 'c';
	ASSERT_SUCC(send(fildes[0], buf, 0, 0));
	buf[0] = 'd';
	ASSERT_SUCC(send(fildes[0], buf, 1, 0));

	ASSERT_RES(recv(fildes[1], buf, 1, 0), _ret == 1 && buf[0] == 'a');
	ASSERT_RES(recv(fildes[1], buf, 1, 0), _ret == 0 && buf[0] == 'a');
	ASSERT_RES(recv(fildes[1], buf, 1, 0), _ret == 0 && buf[0] == 'a');
	ASSERT_RES(recv(fildes[1], buf, 1, 0), _ret == 1 && buf[0] == 'd');

	ASSERT_SUCC(close(fildes[0]));
	ASSERT_SUCC(close(fildes[1]));
}

#include "unix_streamlike_epilogue.h"
