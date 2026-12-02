// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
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

#define UNLINKED_FILE "/tmp/procfs_unlinked_fd"
#define UNLINKED_DIR "/tmp/procfs_unlinked_dir"
#define UNLINKED_DIR_FILE UNLINKED_DIR "/file"

// Checks that `/proc/self/fd/<fd>` reads as exactly `expected`.
#define CHECK_FD_LINK(fd, expected)                                        \
	do {                                                               \
		char proc_path[64], link[PATH_MAX];                        \
		snprintf(proc_path, sizeof(proc_path), "/proc/self/fd/%d", \
			 (fd));                                            \
		ssize_t len = TEST_SUCC(                                   \
			readlink(proc_path, link, sizeof(link) - 1));      \
		link[len] = '\0';                                          \
		TEST_RES(strcmp(link, expected), _ret == 0);               \
	} while (0)

FN_TEST(unlinked_fd_readlink)
{
	int fd = TEST_SUCC(open(UNLINKED_FILE, O_CREAT | O_RDWR, 0644));
	TEST_SUCC(unlink(UNLINKED_FILE));
	CHECK_FD_LINK(fd, UNLINKED_FILE " (deleted)");
	TEST_SUCC(close(fd));

	TEST_SUCC(mkdir(UNLINKED_DIR, 0755));
	int dir_fd = TEST_SUCC(open(UNLINKED_DIR_FILE, O_CREAT | O_RDWR, 0644));
	TEST_SUCC(unlink(UNLINKED_DIR_FILE));
	TEST_SUCC(rmdir(UNLINKED_DIR));
	CHECK_FD_LINK(dir_fd, UNLINKED_DIR_FILE " (deleted)");
	TEST_SUCC(close(dir_fd));
}
END_TEST()
