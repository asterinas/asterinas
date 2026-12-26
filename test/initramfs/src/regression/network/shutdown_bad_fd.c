// SPDX-License-Identifier: MPL-2.0

#include <sys/socket.h>

#include "../common/test.h"

FN_TEST(shutdown_bad_fd_before_how)
{
	TEST(shutdown(-1, 99), EBADF, _ret == -1);
}
END_TEST()
