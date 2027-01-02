// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <sys/uio.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/tmp/writev_not_writable"

FN_TEST(writev_read_only_fd)
{
	int fd;
	char write_buf[8] = "hello";
	char read_buf[8] = { 0 };
	struct iovec iov = { .iov_base = write_buf, .iov_len = 5 };
	struct iovec iov_zero = { .iov_base = write_buf, .iov_len = 0 };

	unlink(TEST_FILE);

	fd = TEST_SUCC(open(TEST_FILE, O_RDWR | O_CREAT | O_TRUNC, 0600));
	TEST_RES(writev(fd, &iov, 1), _ret == 5);
	TEST_SUCC(close(fd));

	/* Read-only fd must reject writev/pwritev (including iov_len == 0) with EBADF. */
	fd = TEST_SUCC(open(TEST_FILE, O_RDONLY));
	TEST_ERRNO(writev(fd, &iov, 1), EBADF);
	TEST_ERRNO(writev(fd, &iov_zero, 1), EBADF);
	TEST_ERRNO(pwritev(fd, &iov, 1, 0), EBADF);
	TEST_ERRNO(pwritev(fd, &iov_zero, 1, 0), EBADF);
	TEST_RES(read(fd, read_buf, sizeof(read_buf)), _ret == 5);
	TEST_SUCC(close(fd));

	fd = TEST_SUCC(open("/dev/null", O_RDONLY));
	TEST_ERRNO(writev(fd, &iov_zero, 1), EBADF);
	TEST_ERRNO(pwritev(fd, &iov_zero, 1, 0), EBADF);
	TEST_SUCC(close(fd));

	TEST_SUCC(unlink(TEST_FILE));
}
END_TEST()
