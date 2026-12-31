// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(fcntl_setfd_ignores_unknown_bits)
{
	int fd = TEST_SUCC(open("/dev/null", O_RDONLY));

	TEST_SUCC(fcntl(fd, F_SETFD, FD_CLOEXEC | 0x100));
	TEST_RES(fcntl(fd, F_GETFD), _ret == FD_CLOEXEC);

	TEST_SUCC(fcntl(fd, F_SETFD, 0x100));
	TEST_RES(fcntl(fd, F_GETFD), _ret == 0);

	TEST_SUCC(close(fd));
}
END_TEST()
