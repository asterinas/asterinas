// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

#define INVALID_TYPE_FLAG 0x100
#define INVALID_HIGH_TYPE_FLAG 0x40000000

FN_TEST(socket_type_flags_invalid_bits)
{
	int low, high;
	int sv[2];

	TEST_ERRNO(socket(AF_INET, SOCK_STREAM | INVALID_TYPE_FLAG, 0), EINVAL);
	TEST_ERRNO(socket(AF_INET, SOCK_DGRAM | INVALID_TYPE_FLAG, 0), EINVAL);
	TEST_ERRNO(socket(AF_UNIX, SOCK_STREAM | INVALID_TYPE_FLAG, 0), EINVAL);
	TEST_ERRNO(socket(AF_INET, SOCK_STREAM | INVALID_HIGH_TYPE_FLAG, 0),
		   EINVAL);
	TEST_ERRNO(socket(AF_INET,
			  SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC |
				  INVALID_TYPE_FLAG,
			  0),
		   EINVAL);
	TEST_ERRNO(socket(AF_INET, SOCK_STREAM | (int)0x80000000, 0), EINVAL);

	TEST_ERRNO(socketpair(AF_UNIX, SOCK_STREAM | INVALID_TYPE_FLAG, 0, sv),
		   EINVAL);
	TEST_ERRNO(socketpair(AF_UNIX,
			      SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC |
				      INVALID_TYPE_FLAG,
			      0, sv),
		   EINVAL);
	TEST_ERRNO(socketpair(AF_UNIX, SOCK_STREAM | (int)0x80000000, 0, sv),
		   EINVAL);

	low = TEST_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	TEST_ERRNO(socket(AF_INET, SOCK_STREAM | INVALID_TYPE_FLAG, 0), EINVAL);
	high = TEST(socket(AF_INET, SOCK_DGRAM, 0), 0,
		    _ret >= 0 && _ret != low);

	TEST_SUCC(close(low));
	TEST_SUCC(close(high));
}
END_TEST()

FN_TEST(socket_type_flags_valid)
{
	int sk, sv[2];
	int flags;

	sk = TEST_SUCC(
		socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0));
	flags = TEST_SUCC(fcntl(sk, F_GETFD));
	TEST_RES(flags, (flags & FD_CLOEXEC) != 0);
	flags = TEST_SUCC(fcntl(sk, F_GETFL));
	TEST_RES(flags, (flags & O_NONBLOCK) != 0);
	TEST_SUCC(close(sk));

	sk = TEST_SUCC(socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));
	flags = TEST_SUCC(fcntl(sk, F_GETFL));
	TEST_RES(flags, (flags & O_NONBLOCK) != 0);
	TEST_SUCC(close(sk));

	sk = TEST_SUCC(socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0));
	flags = TEST_SUCC(fcntl(sk, F_GETFD));
	TEST_RES(flags, (flags & FD_CLOEXEC) != 0);
	TEST_SUCC(close(sk));

	TEST_SUCC(socketpair(
		AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0, sv));
	flags = TEST_SUCC(fcntl(sv[0], F_GETFD));
	TEST_RES(flags, (flags & FD_CLOEXEC) != 0);
	flags = TEST_SUCC(fcntl(sv[0], F_GETFL));
	TEST_RES(flags, (flags & O_NONBLOCK) != 0);
	TEST_SUCC(close(sv[0]));
	TEST_SUCC(close(sv[1]));
}
END_TEST()
