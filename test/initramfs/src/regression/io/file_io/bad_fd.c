// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <unistd.h>
#include <fcntl.h>
#include <sys/sendfile.h>

#include "../../common/test.h"

static int fd;

FN_SETUP(setup)
{
	fd = CHECK(open("/tmp/test_bad_fd", O_RDWR | O_TRUNC | O_CREAT, 0666));
}
END_SETUP()

FN_TEST(bad_fd_lseek)
{
	TEST_ERRNO(lseek(-1, 0, 99), EBADF);
	TEST_ERRNO(lseek(fd, 0, 99), EINVAL);
}
END_TEST()

FN_TEST(bad_fd_sendfile)
{
	TEST_ERRNO(sendfile(-1, -1, NULL, (size_t)-1), EBADF);
	TEST_ERRNO(sendfile(fd, fd, NULL, (size_t)-1), EINVAL);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(close(fd));
	CHECK(unlink("/tmp/test_bad_fd"));
}
END_SETUP()
