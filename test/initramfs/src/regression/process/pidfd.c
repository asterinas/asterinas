// SPDX-License-Identifier: MPL-2.0

#include "../common/test.h"

#include <unistd.h>
#include <sys/wait.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/poll.h>
#include <fcntl.h>
#include <signal.h>

static int child_pid;
static int pid_fd;

FN_BEFORE_ALL(create_child)
{
	child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		while (1) {
			usleep(100);
		}
		exit(EXIT_SUCCESS);
	}
}

FN_TEST(pidfd_open)
{
	pid_fd = ASSERT_SUCC(syscall(SYS_pidfd_open, child_pid, 0));
}

FN_TEST(pidfd_open_invalid_pid)
{
	ASSERT_ERRNO(syscall(SYS_pidfd_open, 0, 0), EINVAL);
	ASSERT_ERRNO(syscall(SYS_pidfd_open, -1, 0), EINVAL);
}

FN_TEST(read_write)
{
	char buf[1] = {};
	ASSERT_ERRNO(read(pid_fd, buf, 1), EINVAL);
	ASSERT_ERRNO(pread(pid_fd, buf, 1, 0), EINVAL);
	ASSERT_ERRNO(write(pid_fd, "a", 1), EINVAL);
	ASSERT_ERRNO(pwrite(pid_fd, "b", 1, 0), EINVAL);
}

FN_TEST(set_nonblocking)
{
	int flags =
		ASSERT_RES(fcntl(pid_fd, F_GETFL, 0), (_ret & O_NONBLOCK) == 0);
	ASSERT_SUCC(fcntl(pid_fd, F_SETFL, flags | O_NONBLOCK));
	ASSERT_RES(fcntl(pid_fd, F_GETFL, 0), (_ret & O_NONBLOCK) != 0);
}

FN_TEST(file_stat)
{
	struct stat file_info;
	ASSERT_RES(fstat(pid_fd, &file_info),
		   file_info.st_mode == 0700 && file_info.st_size == 0 &&
			   file_info.st_blksize == 4096);
}

#define POLL_EVENTS (POLLIN | POLLOUT | POLLHUP | POLLERR)
static struct pollfd pfd;

FN_TEST(poll)
{
	pfd.fd = pid_fd;
	pfd.events = POLL_EVENTS;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == 0);

	ASSERT_SUCC(kill(child_pid, SIGKILL));
	sleep(1);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLIN);
}

FN_TEST(wait)
{
#define P_PIDFD 3
	ASSERT_SUCC(waitid(P_PIDFD, pid_fd, NULL, WEXITED | WNOWAIT));
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLIN);
	ASSERT_SUCC(waitid(P_PIDFD, pid_fd, NULL, WEXITED));
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLHUP));
	ASSERT_ERRNO(waitid(P_PIDFD, pid_fd, NULL, WNOHANG | WEXITED), ECHILD);

	ASSERT_ERRNO(waitid(P_PIDFD, 100, NULL, WNOHANG | WEXITED), EBADF);
	ASSERT_ERRNO(waitid(P_PIDFD, -100, NULL, WNOHANG | WEXITED), EINVAL);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(pid_fd));
}
