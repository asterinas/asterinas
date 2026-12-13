// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

/* Unknown flag bits outside `SOCK_TYPE_MASK` (0xf) and
 * `SOCK_CLOEXEC | SOCK_NONBLOCK`. */
#define INVALID_TYPE_FLAG (0x100)
#define INVALID_HIGH_TYPE_FLAG (0x40000000)

FN_TEST(socket_type_flags_invalid_bits)
{
	int low, high;

	/* Linux's __sys_socket_create() rejects unknown flag bits with
	 * `-EINVAL` instead of silently ignoring them. */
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

	/* A rejected call must not consume a file descriptor slot. */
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
	int sk;
	int flags;

	/* Both flags together and individually must still be honored. */
	sk = TEST_SUCC(socket(AF_INET,
			      SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0));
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
}
END_TEST()
