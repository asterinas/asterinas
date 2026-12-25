// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/tmp/fcntl_owner_regression"

FN_BEFORE_ALL(create)
{
	int fd = ASSERT_SUCC(open(TEST_FILE, O_CREAT | O_RDWR | O_TRUNC, 0666));
	ASSERT_SUCC(close(fd));
}

FN_TEST(dup_shares_owner)
{
	int fd = ASSERT_SUCC(open(TEST_FILE, O_RDWR));
	int duplicated_fd = ASSERT_SUCC(dup(fd));
	int separate_fd = ASSERT_SUCC(open(TEST_FILE, O_RDWR));
	pid_t pid = ASSERT_SUCC(getpid());

	ASSERT_SUCC(fcntl(fd, F_SETOWN, pid));
	ASSERT_RES(syscall(SYS_fcntl, duplicated_fd, F_GETOWN, 0), _ret == pid);
	ASSERT_RES(syscall(SYS_fcntl, separate_fd, F_GETOWN, 0), _ret == 0);

	ASSERT_SUCC(fcntl(duplicated_fd, F_SETOWN, 0));
	ASSERT_RES(syscall(SYS_fcntl, fd, F_GETOWN, 0), _ret == 0);

	ASSERT_SUCC(close(separate_fd));
	ASSERT_SUCC(close(duplicated_fd));
	ASSERT_SUCC(close(fd));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(unlink(TEST_FILE));
}
