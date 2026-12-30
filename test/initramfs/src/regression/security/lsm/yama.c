// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/by_subsystem/capability.h"

enum {
	YAMA_SCOPE_DISABLED = 0,
	YAMA_SCOPE_RELATIONAL = 1,
	TARGET_FD = 100,
};

static const char *YAMA_PTRACE_SCOPE = "/proc/sys/kernel/yama/ptrace_scope";
static const char *TESTFILE = "/tmp/yama_pidfd_getfd_testfile";
static const char *TEST_CONTENT = "Test content\n";

static int saved_scope = YAMA_SCOPE_RELATIONAL;

static int pidfd_open_syscall(pid_t pid)
{
	return syscall(SYS_pidfd_open, pid, 0);
}

static int pidfd_getfd_syscall(int pidfd, int targetfd)
{
	return syscall(SYS_pidfd_getfd, pidfd, targetfd, 0);
}

static int read_scope(void)
{
	char buf[16] = { 0 };
	int fd = open(YAMA_PTRACE_SCOPE, O_RDONLY);
	if (fd < 0)
		return -1;
	ssize_t len = read(fd, buf, sizeof(buf) - 1);
	if (close(fd) < 0 || len <= 0)
		return -1;
	return atoi(buf);
}

static int write_scope(int scope)
{
	char buf[16];
	int len = snprintf(buf, sizeof(buf), "%d\n", scope);
	if (len < 0)
		return -1;

	int fd = open(YAMA_PTRACE_SCOPE, O_WRONLY);
	if (fd < 0)
		return -1;
	ssize_t written = write(fd, buf, len);
	int closed = close(fd);
	return written == len ? closed : -1;
}

static pid_t spawn_target_process(bool drop_ptrace_cap)
{
	int ready_pipe[2];
	ASSERT_SUCC(pipe(ready_pipe));

	pid_t target_pid = ASSERT_SUCC(fork());
	if (target_pid == 0) {
		ASSERT_SUCC(close(ready_pipe[0]));
		if (drop_ptrace_cap) {
			drop_capability(CAP_SYS_PTRACE);
		}

		int fd = ASSERT_SUCC(
			open(TESTFILE, O_CREAT | O_RDWR | O_TRUNC, 0644));
		ASSERT_RES(write(fd, TEST_CONTENT, strlen(TEST_CONTENT)),
			   _ret == (ssize_t)strlen(TEST_CONTENT));
		ASSERT_SUCC(dup2(fd, TARGET_FD));
		ASSERT_SUCC(close(fd));
		die_with_worker();
		ASSERT_RES(write(ready_pipe[1], "1", 1), _ret == 1);
		ASSERT_SUCC(close(ready_pipe[1]));

		pause();
		_exit(EXIT_SUCCESS);
	}

	ASSERT_SUCC(close(ready_pipe[1]));
	char ready = '\0';
	ASSERT_RES(read(ready_pipe[0], &ready, 1), _ret == 1);
	ASSERT_SUCC(close(ready_pipe[0]));
	return target_pid;
}

static bool cleanup_target_process(pid_t target_pid)
{
	if (target_pid <= 0)
		return false;

	int status;
	int killed = kill(target_pid, SIGKILL);
	pid_t waited = waitpid(target_pid, &status, 0);
	unlink(TESTFILE);
	return killed == 0 && waited == target_pid && WIFSIGNALED(status) &&
	       WTERMSIG(status) == SIGKILL;
}

FN_BEFORE_ALL(save_initial_scope)
{
	saved_scope = ASSERT_SUCC(read_scope());
}

FN_TEST(procfs_roundtrip)
{
	int written = write_scope(YAMA_SCOPE_DISABLED);
	int scope = read_scope();
	ASSERT_SUCC(write_scope(saved_scope));
	ASSERT(written == 0);
	ASSERT(scope == YAMA_SCOPE_DISABLED);
	ASSERT_RES(read_scope(), _ret == saved_scope);
}

static void check_sibling_access(int scope)
{
	pid_t target_pid = spawn_target_process(true);
	int written = write_scope(scope);
	pid_t sibling = written == 0 ? fork() : -1;
	if (sibling == 0) {
		drop_capability(CAP_SYS_PTRACE);

		int pidfd = ASSERT_SUCC(pidfd_open_syscall(target_pid));
		if (scope == YAMA_SCOPE_RELATIONAL) {
			ASSERT_ERRNO(pidfd_getfd_syscall(pidfd, TARGET_FD),
				     EPERM);
		} else {
			int fd = ASSERT_SUCC(
				pidfd_getfd_syscall(pidfd, TARGET_FD));
			char buf[32] = { 0 };
			ASSERT_SUCC(pread(fd, buf, sizeof(buf) - 1, 0));
			ASSERT_SUCC(close(fd));
			ASSERT(strcmp(buf, TEST_CONTENT) == 0);
		}
		ASSERT_SUCC(close(pidfd));
		_exit(EXIT_SUCCESS);
	}

	bool ok = wait_for_child_success(sibling);
	bool target_killed = cleanup_target_process(target_pid);
	ASSERT_SUCC(write_scope(saved_scope));
	ASSERT(written == 0);
	ASSERT(ok);
	ASSERT(target_killed);
}

FN_TEST(relational_denies_sibling_pidfd_getfd)
{
	check_sibling_access(YAMA_SCOPE_RELATIONAL);
}

FN_TEST(disabled_allows_sibling_pidfd_getfd)
{
	check_sibling_access(YAMA_SCOPE_DISABLED);
}
