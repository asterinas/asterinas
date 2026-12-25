// SPDX-License-Identifier: MPL-2.0

#include <unistd.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <pthread.h>
#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <errno.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include "../common/test.h"

static int pidfd;
static pid_t pid;
static int fd;
static int target_fd;
static const char *TESTFILE = "/tmp/pidfd_getfd_testfile";
static int invalid_pidfd = -1;

static int pidfd_open(pid_t pid, unsigned int flags)
{
	return syscall(SYS_pidfd_open, pid, flags);
}

static int pidfd_getfd(int pidfd, int targetfd, unsigned int flags)
{
	return syscall(SYS_pidfd_getfd, pidfd, targetfd, flags);
}

FN_TEST(pidfd_getfd_valid)
{
	int ready[2];
	ASSERT_SUCC(pipe(ready));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		ASSERT_SUCC(close(ready[0]));
		fd = ASSERT_SUCC(
			open(TESTFILE, O_CREAT | O_RDWR | O_TRUNC, 0644));

		ASSERT_RES(write(fd, "Test content\n", 13), _ret == 13);
		ASSERT_RES(write(ready[1], &fd, sizeof(fd)),
			   _ret == sizeof(fd));
		ASSERT_SUCC(close(ready[1]));

		pause();
		exit(0);
	}

	// Close the parent's copy so `read()` sees EOF if the child dies
	// before sending the descriptor number.
	ASSERT_SUCC(close(ready[1]));
	ASSERT_RES(read(ready[0], &fd, sizeof(fd)), _ret == sizeof(fd));
	ASSERT_SUCC(close(ready[0]));

	pidfd = ASSERT_SUCC(pidfd_open(pid, 0));
	target_fd = ASSERT_SUCC(pidfd_getfd(pidfd, fd, 0));

	char buffer[128] = { 0 };
	ASSERT_RES(pread(target_fd, buffer, sizeof(buffer), 0),
		   strcmp(buffer, "Test content\n") == 0);

	ASSERT_SUCC(close(target_fd));
	ASSERT_SUCC(close(pidfd));
	ASSERT_SUCC(unlink(TESTFILE));

	int status;
	ASSERT_SUCC(kill(pid, SIGKILL));
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
}

FN_TEST(pidfd_getfd_after_child_exits)
{
	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		exit(0);
	}
	ASSERT_SUCC(waitid(P_PID, pid, NULL,
			   WNOWAIT | WEXITED)); // Ensure the child has exited
	pidfd = ASSERT_SUCC(pidfd_open(pid, 0));

	ASSERT_ERRNO(pidfd_getfd(pidfd, fd, 0), ESRCH);
	ASSERT_SUCC(waitpid(pid, NULL, 0));
	ASSERT_ERRNO(pidfd_getfd(pidfd, fd, 0), ESRCH);

	ASSERT_SUCC(close(pidfd));
}

FN_TEST(pidfd_getfd_errnos)
{
	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		exit(0);
	}
	ASSERT_SUCC(waitid(P_PID, pid, NULL,
			   WNOWAIT | WEXITED)); // Ensure the child has exited
	pidfd = ASSERT_SUCC(pidfd_open(pid, 0));

	ASSERT_ERRNO(pidfd_getfd(invalid_pidfd, fd, 0), EBADF);
	ASSERT_ERRNO(pidfd_getfd(pidfd, -1, 0), ESRCH);
	ASSERT_ERRNO(pidfd_getfd(pidfd, fd, 1), EINVAL);

	ASSERT_SUCC(waitpid(pid, NULL, 0));
	ASSERT_SUCC(close(pidfd));
}
