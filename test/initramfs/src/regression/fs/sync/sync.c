// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/tmp/syncfs_test_file"

FN_TEST(syncfs_file)
{
	int fd = ASSERT_SUCC(open(TEST_FILE, O_CREAT | O_RDWR | O_TRUNC, 0600));

	ASSERT_SUCC(syncfs(fd));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(TEST_FILE));
}

FN_TEST(syncfs_pipe)
{
	int fds[2];

	ASSERT_SUCC(pipe(fds));
	ASSERT_SUCC(syncfs(fds[0]));
	ASSERT_SUCC(syncfs(fds[1]));
	ASSERT_SUCC(close(fds[0]));
	ASSERT_SUCC(close(fds[1]));
}

FN_TEST(syncfs_bad_fd)
{
	ASSERT_ERRNO(syncfs(-1), EBADF);
}

FN_TEST(syncfs_opath_fd)
{
	int fd = ASSERT_SUCC(open(TEST_FILE, O_CREAT | O_RDWR | O_TRUNC, 0600));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(TEST_FILE, O_PATH));
	ASSERT_ERRNO(syncfs(fd), EBADF);
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(TEST_FILE));
}
