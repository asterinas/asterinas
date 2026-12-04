// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(fd_symlink_size)
{
	const off_t expected_size = 64;
	char path[32];
	struct stat st;
	int fd = TEST_SUCC(open("/dev/null", O_RDONLY));

	snprintf(path, sizeof(path), "/proc/self/fd/%d", fd);
	TEST_RES(lstat(path, &st), _ret == 0 && st.st_size == expected_size);
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(invalid_fd)
{
	TEST_ERRNO(open("/proc/self/fd/2147483647", O_RDONLY), ENOENT);
	TEST_ERRNO(open("/proc/self/fd/2147483648", O_RDONLY), ENOENT);
	TEST_ERRNO(open("/proc/self/fd/2147483649", O_RDONLY), ENOENT);

	TEST_ERRNO(open("/proc/self/fd/4294967295", O_RDONLY), ENOENT);
	TEST_ERRNO(open("/proc/self/fd/4294967296", O_RDONLY), ENOENT);
	TEST_ERRNO(open("/proc/self/fd/4294967297", O_RDONLY), ENOENT);

	TEST_ERRNO(open("/proc/self/fd/-1", O_RDONLY), ENOENT);
	TEST_ERRNO(open("/proc/self/fd/-2147483648", O_RDONLY), ENOENT);
	TEST_ERRNO(open("/proc/self/fd/-4294967296", O_RDONLY), ENOENT);
}
END_TEST()
