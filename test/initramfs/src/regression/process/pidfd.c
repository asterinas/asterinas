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
static struct pollfd pfd = {
	.fd = -1,
	.events = POLLIN | POLLOUT | POLLHUP | POLLERR,
};

FN_BEFORE_ALL(create_child)
{
	child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		die_with_worker();
		for (;;)
			pause();
	}
}

// A new worker may start after the `pidfd_open` case.
// Open a descriptor for its child on first use.
static int child_pidfd(void)
{
	if (pfd.fd < 0)
		pfd.fd = ASSERT_SUCC(syscall(SYS_pidfd_open, child_pid, 0));
	return pfd.fd;
}

FN_TEST(pidfd_open)
{
	child_pidfd();
}

FN_TEST(pidfd_open_invalid_pid)
{
	ASSERT_ERRNO(syscall(SYS_pidfd_open, 0, 0), EINVAL);
	ASSERT_ERRNO(syscall(SYS_pidfd_open, -1, 0), EINVAL);
}

FN_TEST(read_write)
{
	int pid_fd = child_pidfd();
	char buf[1] = {};
	ASSERT_ERRNO(read(pid_fd, buf, 1), EINVAL);
	ASSERT_ERRNO(pread(pid_fd, buf, 1, 0), EINVAL);
	ASSERT_ERRNO(write(pid_fd, "a", 1), EINVAL);
	ASSERT_ERRNO(pwrite(pid_fd, "b", 1, 0), EINVAL);
}

FN_TEST(set_nonblocking)
{
	int pid_fd = child_pidfd();
	int flags =
		ASSERT_RES(fcntl(pid_fd, F_GETFL, 0), (_ret & O_NONBLOCK) == 0);
	ASSERT_SUCC(fcntl(pid_fd, F_SETFL, flags | O_NONBLOCK));
	ASSERT_RES(fcntl(pid_fd, F_GETFL, 0), (_ret & O_NONBLOCK) != 0);
}

FN_TEST(file_stat)
{
	int pid_fd = child_pidfd();
	struct stat file_info;
	ASSERT_RES(fstat(pid_fd, &file_info),
		   file_info.st_mode == 0700 && file_info.st_size == 0 &&
			   file_info.st_blksize == 4096);
}

FN_TEST(poll)
{
	child_pidfd();
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == 0);

	ASSERT_SUCC(kill(child_pid, SIGKILL));
	sleep(1);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLIN);
}

FN_TEST(wait)
{
#define P_PIDFD 3
	// If this worker started here, `poll` never killed its child.
	// Terminate it before waiting for an exit event.
	if (pfd.fd < 0) {
		child_pidfd();
		ASSERT_SUCC(kill(child_pid, SIGKILL));
	}
	int pid_fd = pfd.fd;

	ASSERT_SUCC(waitid(P_PIDFD, pid_fd, NULL, WEXITED | WNOWAIT));
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLIN);
	siginfo_t info = { 0 };
	ASSERT_SUCC(waitid(P_PIDFD, pid_fd, &info, WEXITED));
	ASSERT(info.si_code == CLD_KILLED && info.si_status == SIGKILL);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLHUP));
	ASSERT_ERRNO(waitid(P_PIDFD, pid_fd, NULL, WNOHANG | WEXITED), ECHILD);

	ASSERT_ERRNO(waitid(P_PIDFD, 100, NULL, WNOHANG | WEXITED), EBADF);
	ASSERT_ERRNO(waitid(P_PIDFD, -100, NULL, WNOHANG | WEXITED), EINVAL);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(pfd.fd));
}
