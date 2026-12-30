// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <sched.h>
#include <signal.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/syscall.h>
#include <sys/wait.h>

#include "../../common/test.h"

FN_TEST(set_ns_empty_flags)
{
	int fd_ns = ASSERT_SUCC(open("/proc/self/ns/user", O_RDONLY));
	ASSERT_ERRNO(setns(fd_ns, 0), EINVAL);
	ASSERT_SUCC(close(fd_ns));

	pid_t pid = getpid();
	int pidfd = ASSERT_SUCC(syscall(SYS_pidfd_open, pid, 0));
	ASSERT_ERRNO(setns(pidfd, 0), EINVAL);
	ASSERT_SUCC(close(pidfd));
}

FN_TEST(set_self_ns)
{
	// It is not permitted to use setns() to reenter the caller's
	// current user namespace. This is different from other namespaces.
	int fd_ns = ASSERT_SUCC(open("/proc/self/ns/user", O_RDONLY));
	ASSERT_ERRNO(setns(fd_ns, CLONE_NEWUSER), EINVAL);
	ASSERT_SUCC(close(fd_ns));

	pid_t pid = getpid();
	int pidfd = ASSERT_SUCC(syscall(SYS_pidfd_open, pid, 0));
	ASSERT_ERRNO(setns(pidfd, CLONE_NEWUSER), EINVAL);
	ASSERT_SUCC(close(pidfd));
}

FN_TEST(set_pidfd_self_uts)
{
	pid_t pid = getpid();
	int pidfd = ASSERT_SUCC(syscall(SYS_pidfd_open, pid, 0));

	ASSERT_SUCC(setns(pidfd, CLONE_NEWUTS));

	ASSERT_SUCC(close(pidfd));
}

FN_TEST(set_pidfd_reaped_process)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0)
		_exit(0);

	int pidfd = ASSERT_SUCC(syscall(SYS_pidfd_open, pid, 0));

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	ASSERT_ERRNO(setns(pidfd, CLONE_NEWUTS), ESRCH);

	ASSERT_SUCC(close(pidfd));
}

FN_TEST(set_pidfd_exited_process)
{
	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		char ok = 'K';
		ASSERT_RES(write(pipefd[1], &ok, 1), _ret == 1);
		ASSERT_SUCC(close(pipefd[1]));
		die_with_worker();
		pause();
		_exit(1);
	}

	ASSERT_SUCC(close(pipefd[1]));
	char buf;
	ASSERT_RES(read(pipefd[0], &buf, 1), _ret == 1 && buf == 'K');
	ASSERT_SUCC(close(pipefd[0]));

	int pidfd = ASSERT_SUCC(syscall(SYS_pidfd_open, pid, 0));
	ASSERT_SUCC(kill(pid, SIGKILL));
	ASSERT_SUCC(waitid(P_PID, pid, NULL, WNOWAIT | WEXITED));

	ASSERT_ERRNO(setns(pidfd, CLONE_NEWUTS), ESRCH);

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);

	ASSERT_SUCC(close(pidfd));
}

FN_TEST(set_ns_file_flags_mismatch)
{
	int fd_ns = ASSERT_SUCC(open("/proc/self/ns/uts", O_RDONLY));

	ASSERT_ERRNO(setns(fd_ns, CLONE_NEWIPC), EINVAL);
	ASSERT_ERRNO(setns(fd_ns, CLONE_NEWNET), EINVAL);

	ASSERT_SUCC(close(fd_ns));
}

FN_TEST(set_ns_non_namespace_fd)
{
	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	ASSERT_ERRNO(setns(pipefd[0], 0), EINVAL);
	ASSERT_ERRNO(setns(pipefd[0], CLONE_NEWUTS), EINVAL);

	ASSERT_SUCC(close(pipefd[0]));
	ASSERT_SUCC(close(pipefd[1]));
}
