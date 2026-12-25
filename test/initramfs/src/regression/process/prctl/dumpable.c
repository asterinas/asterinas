// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/capability.h>
#include <linux/prctl.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "../../common/test.h"
#include "../../common/yama_ptrace_scope.h"

#define EXEC_EXPECT_ENV "DUMPABLE_EXEC_EXPECT"
#define EXEC_SYNC_READ_FD_ENV "DUMPABLE_EXEC_SYNC_READ_FD"
#define EXEC_SYNC_WRITE_FD_ENV "DUMPABLE_EXEC_SYNC_WRITE_FD"
#define HELPER_PATH "/tmp/dumpable_exec_helper"
#define TEST_UID 1000
#define TEST_GID 1000
#define CLONE_STACK_SIZE (64 * 1024)
#define CLOEXEC_TEST_FD 60
#define KEEP_TEST_FD 61

static int copy_self_exe(const char *dst_path, mode_t mode)
{
	int src = open("/proc/self/exe", O_RDONLY);
	if (src < 0)
		return -1;

	if (unlink(dst_path) < 0 && errno != ENOENT) {
		int saved = errno;
		close(src);
		errno = saved;
		return -1;
	}
	errno = 0;

	int dst = open(dst_path, O_WRONLY | O_CREAT | O_TRUNC, mode);
	if (dst < 0) {
		int saved = errno;
		close(src);
		errno = saved;
		return -1;
	}

	char buf[8192];
	for (;;) {
		ssize_t n = read(src, buf, sizeof(buf));
		if (n < 0) {
			if (errno == EINTR)
				continue;
			int saved = errno;
			close(src);
			close(dst);
			unlink(dst_path);
			errno = saved;
			return -1;
		}
		if (n == 0)
			break;
		ssize_t off = 0;
		while (off < n) {
			ssize_t w = write(dst, buf + off, (size_t)(n - off));
			if (w < 0) {
				if (errno == EINTR)
					continue;
				int saved = errno;
				close(src);
				close(dst);
				unlink(dst_path);
				errno = saved;
				return -1;
			}
			off += w;
		}
	}

	if (fchmod(dst, mode) < 0) {
		int saved = errno;
		close(src);
		close(dst);
		unlink(dst_path);
		errno = saved;
		return -1;
	}

	close(src);
	close(dst);
	errno = 0;
	return 0;
}

static int wait_child_exit_zero(pid_t pid)
{
	int status = 0;
	CHECK_WITH(waitpid(pid, &status, 0), _ret == pid);
	return WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS;
}

static int try_open_proc_file(pid_t target, const char *leaf, int flags)
{
	char path[128];
	CHECK(snprintf(path, sizeof(path), "/proc/%d/%s", (int)target, leaf));
	errno = 0;
	int fd = open(path, flags);
	if (fd >= 0) {
		CHECK(close(fd));
		return 0;
	}
	int err = errno;
	errno = 0;
	return err;
}

FN_SETUP(exec_child_check)
{
	const char *expect_env = getenv(EXEC_EXPECT_ENV);
	if (!expect_env)
		return;

	int expected = atoi(expect_env);
	CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == expected);

	const char *rfd_env = getenv(EXEC_SYNC_READ_FD_ENV);
	const char *wfd_env = getenv(EXEC_SYNC_WRITE_FD_ENV);
	if (rfd_env && wfd_env) {
		int rfd = atoi(rfd_env);
		int wfd = atoi(wfd_env);
		char tok = 0;

		CHECK_WITH(write(wfd, "A", 1), _ret == 1);
		CHECK_WITH(read(rfd, &tok, 1), _ret == 1 && tok == 'B');
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == expected);
		CHECK(close(rfd));
		CHECK(close(wfd));
	}

	_exit(EXIT_SUCCESS);
}
END_SETUP()

FN_TEST(get_set_and_validate)
{
	TEST_RES(prctl(PR_GET_DUMPABLE), _ret == 1);

	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		// Invalid values must fail with EINVAL without changing state,
		// including values >= 256 that would truncate if cast to u8.
		CHECK_WITH(prctl(PR_SET_DUMPABLE, 2UL),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_SET_DUMPABLE, 3UL),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_SET_DUMPABLE, 256UL),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_SET_DUMPABLE, 257UL),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_SET_DUMPABLE, ULONG_MAX),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		CHECK(prctl(PR_SET_DUMPABLE, 0UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		CHECK_WITH(prctl(PR_SET_DUMPABLE, 2UL),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_SET_DUMPABLE, 257UL),
			   _ret == -1 && errno == EINVAL);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		_exit(EXIT_SUCCESS);
	}

	TEST_RES(wait_child_exit_zero(child), _ret == 1);
	TEST_RES(prctl(PR_GET_DUMPABLE), _ret == 1);
}
END_TEST()

FN_TEST(fork_inherits_dumpable)
{
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK(prctl(PR_SET_DUMPABLE, 0UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		pid_t grandchild = CHECK(fork());
		if (grandchild == 0) {
			CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
			CHECK(prctl(PR_SET_DUMPABLE, 1UL));
			CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
			_exit(EXIT_SUCCESS);
		}
		CHECK_WITH(wait_child_exit_zero(grandchild), _ret == 1);

		// Grandchild mutation must not affect the parent process.
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		pid_t grandchild2 = CHECK(fork());
		if (grandchild2 == 0) {
			CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
			_exit(EXIT_SUCCESS);
		}
		CHECK_WITH(wait_child_exit_zero(grandchild2), _ret == 1);
		_exit(EXIT_SUCCESS);
	}

	TEST_RES(wait_child_exit_zero(child), _ret == 1);
}
END_TEST()

FN_TEST(cred_change_clears_dumpable)
{
	SKIP_TEST_IF(geteuid() != 0);

	// 1. setresuid changing euid clears dumpable.
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		CHECK(setresuid(-1, TEST_UID, -1));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 2. setuid changing euid clears dumpable; failed setuid preserves 1.
	child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK(setuid(TEST_UID));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(setuid(0), _ret == -1 && errno == EPERM);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 3. setgid and setresgid changing egid clear dumpable.
	child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK(setresgid(-1, TEST_GID, -1));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK(setgid(TEST_GID + 1));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 4. setfsuid and setfsgid clear dumpable on change, not on no-op/query.
	child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK_WITH(syscall(SYS_setfsuid, TEST_UID), _ret == 0);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(syscall(SYS_setfsuid, TEST_UID), _ret == TEST_UID);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		CHECK_WITH(syscall(SYS_setfsuid, -1), _ret == TEST_UID);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		CHECK_WITH(syscall(SYS_setfsgid, TEST_GID), _ret == 0);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(syscall(SYS_setfsgid, TEST_GID), _ret == TEST_GID);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		CHECK_WITH(syscall(SYS_setfsgid, -1), _ret == TEST_GID);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 5. No-op set*uid/set*gid, ruid/suid-only changes, and capset drops
	//    must preserve dumpability.
	child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK(setuid(0));
		CHECK(setresuid(0, 0, 0));
		CHECK(setgid(0));
		CHECK(setresgid(0, 0, 0));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		// Change only ruid and suid while keeping euid/fsuid at 0.
		CHECK(setresuid(TEST_UID, -1, TEST_UID));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		// Dropping capabilities via capset keeps permitted a subset.
		drop_capability(CAP_SYS_PTRACE);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);
}
END_TEST()

FN_TEST(execve_updates_dumpable)
{
	SKIP_TEST_IF(geteuid() != 0);

	TEST_RES(copy_self_exe(HELPER_PATH, 0755), _ret == 0);

	// 1. Normal readable exec resets dumpable from 0 to 1.
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		char *const argv[] = { "dumpable", NULL };
		char *const envp[] = { EXEC_EXPECT_ENV "=1", NULL };
		CHECK(prctl(PR_SET_DUMPABLE, 0UL));
		CHECK(execve("/proc/self/exe", argv, envp));
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 2. Non-root normal readable exec resets dumpable from 0 to 1.
	child = TEST_SUCC(fork());
	if (child == 0) {
		char *const argv[] = { "dumpable", NULL };
		char *const envp[] = { EXEC_EXPECT_ENV "=1", NULL };
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		CHECK(execve(HELPER_PATH, argv, envp));
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 3. Execute-only (unreadable) binary forces dumpable to 0.
	TEST_SUCC(chmod(HELPER_PATH, 0111));
	child = TEST_SUCC(fork());
	if (child == 0) {
		char *const argv[] = { "dumpable", NULL };
		char *const envp[] = { EXEC_EXPECT_ENV "=0", NULL };
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		CHECK(execve(HELPER_PATH, argv, envp));
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 4. Setuid-root binary forces dumpable to 0.
	TEST_SUCC(chmod(HELPER_PATH, 04755));
	child = TEST_SUCC(fork());
	if (child == 0) {
		char *const argv[] = { "dumpable", NULL };
		char *const envp[] = { EXEC_EXPECT_ENV "=0", NULL };
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK(execve(HELPER_PATH, argv, envp));
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	// 5. With PR_SET_NO_NEW_PRIVS, setuid is ignored so dumpable resets to 1.
	child = TEST_SUCC(fork());
	if (child == 0) {
		char *const argv[] = { "dumpable", NULL };
		char *const envp[] = { EXEC_EXPECT_ENV "=1", NULL };
		CHECK(prctl(PR_SET_NO_NEW_PRIVS, 1UL, 0UL, 0UL, 0UL));
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		CHECK(execve(HELPER_PATH, argv, envp));
	}
	TEST_RES(wait_child_exit_zero(child), _ret == 1);

	TEST_SUCC(unlink(HELPER_PATH));
}
END_TEST()

static void set_caps_lo(uint32_t effective, uint32_t permitted)
{
	struct __user_cap_data_struct cap_data[2] = { 0 };

	cap_data[0].effective = effective;
	cap_data[0].permitted = permitted;
	write_cap_data(cap_data);
}

static int probe_maps_with_caps(pid_t target, uint32_t effective,
				uint32_t permitted)
{
	int res_pipe[2];
	CHECK(pipe(res_pipe));

	pid_t accessor = CHECK(fork());
	if (accessor == 0) {
		CHECK(close(res_pipe[0]));
		set_caps_lo(effective, permitted);
		int err = try_open_proc_file(target, "maps", O_RDONLY);
		CHECK_WITH(write(res_pipe[1], &err, sizeof(err)),
			   _ret == (ssize_t)sizeof(err));
		CHECK(close(res_pipe[1]));
		_exit(EXIT_SUCCESS);
	}
	CHECK(close(res_pipe[1]));

	int err = -1;
	CHECK_WITH(read(res_pipe[0], &err, sizeof(err)),
		   _ret == (ssize_t)sizeof(err));
	CHECK(close(res_pipe[0]));
	CHECK_WITH(wait_child_exit_zero(accessor), _ret == 1);
	return err;
}

FN_TEST(non_dumpable_alien_access)
{
	SKIP_TEST_IF(geteuid() != 0);

	const uint32_t sys_ptrace = 1U << CAP_SYS_PTRACE;
	struct __user_cap_data_struct cur_caps[2] = { 0 };
	read_cap_data(cur_caps);
	SKIP_TEST_IF((cur_caps[0].effective & sys_ptrace) == 0 ||
		     (cur_caps[0].permitted & sys_ptrace) == 0);

	// 1. `/proc/<pid>/maps` (PTRACE_MODE_READ_FSCREDS): independent of Yama scope.
	// Clear all capabilities in the target and unprivileged probes (rather
	// than dropping only CAP_SYS_PTRACE) so Linux's CAP_PERFMON /
	// CAP_SYS_ADMIN fallback for `/proc/<pid>/maps` does not mask the
	// non-dumpable access check (see proc(5) and ptrace(2)).
	int p2t[2], t2p[2];
	TEST_SUCC(pipe(p2t));
	TEST_SUCC(pipe(t2p));

	pid_t target = TEST_SUCC(fork());
	if (target == 0) {
		CHECK(close(p2t[1]));
		CHECK(close(t2p[0]));

		set_caps_lo(0, 0);
		CHECK(prctl(PR_SET_DUMPABLE, 0UL));
		CHECK_WITH(write(t2p[1], "1", 1), _ret == 1);

		char cmd = 0;
		CHECK_WITH(read(p2t[0], &cmd, 1), _ret == 1);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(write(t2p[1], "2", 1), _ret == 1);

		CHECK_WITH(read(p2t[0], &cmd, 1), _ret == 1);
		CHECK(close(p2t[0]));
		CHECK(close(t2p[1]));
		_exit(EXIT_SUCCESS);
	}
	TEST_SUCC(close(p2t[0]));
	TEST_SUCC(close(t2p[1]));

	char ack = 0;
	TEST_RES(read(t2p[0], &ack, 1), _ret == 1 && ack == '1');

	// Non-dumpable target: same-UID caller without effective CAP_SYS_PTRACE
	// gets EACCES (even if CAP_SYS_PTRACE is permitted), while effective
	// CAP_SYS_PTRACE alone succeeds.
	TEST_RES(probe_maps_with_caps(target, 0, 0), _ret == EACCES);
	TEST_RES(probe_maps_with_caps(target, 0, sys_ptrace), _ret == EACCES);
	TEST_RES(probe_maps_with_caps(target, sys_ptrace, sys_ptrace),
		 _ret == 0);

	// Restoring dumpable to 1 re-enables same-UID access without CAP_SYS_PTRACE.
	TEST_RES(write(p2t[1], "G", 1), _ret == 1);
	TEST_RES(read(t2p[0], &ack, 1), _ret == 1 && ack == '2');
	TEST_RES(probe_maps_with_caps(target, 0, 0), _ret == 0);

	TEST_RES(write(p2t[1], "Q", 1), _ret == 1);
	TEST_SUCC(close(p2t[1]));
	TEST_SUCC(close(t2p[0]));
	TEST_RES(wait_child_exit_zero(target), _ret == 1);

	// 2. `/proc/<pid>/mem` (PTRACE_MODE_ATTACH_FSCREDS) from direct parent without
	//    capabilities (allowed by Yama Relational/Disabled, blocked by non-dumpable).
	SKIP_TEST_IF(access("/proc/sys/kernel/yama/ptrace_scope", R_OK) == 0 &&
		     read_yama_scope() > YAMA_SCOPE_RELATIONAL);

	pid_t parent_probe = TEST_SUCC(fork());
	if (parent_probe == 0) {
		set_caps_lo(0, 0);

		int c_p2t[2], c_t2p[2];
		CHECK(pipe(c_p2t));
		CHECK(pipe(c_t2p));

		pid_t subtarget = CHECK(fork());
		if (subtarget == 0) {
			CHECK(close(c_p2t[1]));
			CHECK(close(c_t2p[0]));

			CHECK(prctl(PR_SET_DUMPABLE, 0UL));
			CHECK_WITH(write(c_t2p[1], "1", 1), _ret == 1);

			char cmd = 0;
			CHECK_WITH(read(c_p2t[0], &cmd, 1), _ret == 1);
			CHECK(prctl(PR_SET_DUMPABLE, 1UL));
			CHECK_WITH(write(c_t2p[1], "2", 1), _ret == 1);

			CHECK_WITH(read(c_p2t[0], &cmd, 1), _ret == 1);
			_exit(EXIT_SUCCESS);
		}
		CHECK(close(c_p2t[0]));
		CHECK(close(c_t2p[1]));

		char sub_ack = 0;
		CHECK_WITH(read(c_t2p[0], &sub_ack, 1),
			   _ret == 1 && sub_ack == '1');
		CHECK_WITH(try_open_proc_file(subtarget, "mem", O_RDWR),
			   _ret == EACCES);

		CHECK_WITH(write(c_p2t[1], "G", 1), _ret == 1);
		CHECK_WITH(read(c_t2p[0], &sub_ack, 1),
			   _ret == 1 && sub_ack == '2');
		CHECK_WITH(try_open_proc_file(subtarget, "mem", O_RDWR),
			   _ret == 0);

		CHECK_WITH(write(c_p2t[1], "Q", 1), _ret == 1);
		CHECK(close(c_p2t[1]));
		CHECK(close(c_t2p[0]));
		CHECK_WITH(wait_child_exit_zero(subtarget), _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(parent_probe), _ret == 1);
}
END_TEST()

struct clone_vm_share_arg {
	int p2v_r;
	int p2v_w;
	int v2p_r;
	int v2p_w;
};

// Runs in a `CLONE_VM` child sharing TLS and memory with its parent; avoid
// `CHECK()` / `exit()` and keep execution strictly turn-based via pipes.
static int clone_vm_share_child(void *raw_arg)
{
	struct clone_vm_share_arg *arg = raw_arg;
	char tok = 0;

	if (read(arg->p2v_r, &tok, 1) != 1 || tok != 'S')
		_exit(10);
	close(arg->p2v_w);
	close(arg->v2p_r);

	if (prctl(PR_GET_DUMPABLE) != 1)
		_exit(11);
	if (prctl(PR_SET_DUMPABLE, 0UL) != 0)
		_exit(12);
	if (write(arg->v2p_w, "1", 1) != 1)
		_exit(13);

	if (read(arg->p2v_r, &tok, 1) != 1 || tok != '2')
		_exit(14);
	if (prctl(PR_GET_DUMPABLE) != 1)
		_exit(15);

	close(arg->p2v_r);
	close(arg->v2p_w);
	return EXIT_SUCCESS;
}

struct clone_vm_exec_arg {
	int go_rfd;
	int go_wfd;
	int close_fd0;
	int close_fd1;
	int pre_exec_expected;
	const char *exec_path;
	char *const *argv;
	char *const *envp;
};

static int clone_vm_exec_child(void *raw_arg)
{
	struct clone_vm_exec_arg *arg = raw_arg;
	char tok = 0;

	if (read(arg->go_rfd, &tok, 1) != 1 || tok != 'S')
		_exit(10);
	close(arg->go_rfd);
	close(arg->go_wfd);
	if (arg->close_fd0 >= 0)
		close(arg->close_fd0);
	if (arg->close_fd1 >= 0)
		close(arg->close_fd1);

	if (prctl(PR_GET_DUMPABLE) != arg->pre_exec_expected)
		_exit(11);

	execve(arg->exec_path, arg->argv, arg->envp);
	_exit(12);
}

FN_TEST(clone_vm_shares_and_exec_detaches_dumpable)
{
	SKIP_TEST_IF(geteuid() != 0);

	const uint32_t sys_ptrace = 1U << CAP_SYS_PTRACE;
	struct __user_cap_data_struct cur_caps[2] = { 0 };
	read_cap_data(cur_caps);
	SKIP_TEST_IF((cur_caps[0].effective & sys_ptrace) == 0 ||
		     (cur_caps[0].permitted & sys_ptrace) == 0);

	// 1. `clone(CLONE_VM | SIGCHLD)` shares dumpability with the parent,
	//    and alien-access checks on the parent observe the shared state.
	int p2h[2], h2p[2];
	TEST_SUCC(pipe(p2h));
	TEST_SUCC(pipe(h2p));

	pid_t holder = TEST_SUCC(fork());
	if (holder == 0) {
		CHECK(close(p2h[1]));
		CHECK(close(h2p[0]));
		set_caps_lo(0, 0);

		int p2v[2], v2p[2];
		CHECK(pipe(p2v));
		CHECK(pipe(v2p));

		void *stack = CHECK_WITH(
			mmap(NULL, CLONE_STACK_SIZE, PROT_READ | PROT_WRITE,
			     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			_ret != MAP_FAILED);

		struct clone_vm_share_arg arg = {
			.p2v_r = p2v[0],
			.p2v_w = p2v[1],
			.v2p_r = v2p[0],
			.v2p_w = v2p[1],
		};

		pid_t vm_child = clone(clone_vm_share_child,
				       (char *)stack + CLONE_STACK_SIZE,
				       CLONE_VM | SIGCHLD, &arg);
		if (vm_child < 0)
			_exit(20);

		close(p2v[0]);
		close(v2p[1]);

		char tok = 0;
		if (write(p2v[1], "S", 1) != 1)
			_exit(21);
		if (read(v2p[0], &tok, 1) != 1 || tok != '1')
			_exit(22);

		if (prctl(PR_GET_DUMPABLE) != 0)
			_exit(23);
		if (write(h2p[1], "1", 1) != 1)
			_exit(24);
		if (read(p2h[0], &tok, 1) != 1 || tok != 'G')
			_exit(25);

		if (prctl(PR_SET_DUMPABLE, 1UL) != 0)
			_exit(26);
		if (write(p2v[1], "2", 1) != 1)
			_exit(27);

		int status = 0;
		if (waitpid(vm_child, &status, 0) != vm_child)
			_exit(28);
		CHECK(munmap(stack, CLONE_STACK_SIZE));
		CHECK(close(p2v[1]));
		CHECK(close(v2p[0]));
		CHECK_WITH(WIFEXITED(status) &&
				   WEXITSTATUS(status) == EXIT_SUCCESS,
			   _ret == 1);

		CHECK_WITH(write(h2p[1], "2", 1), _ret == 1);
		CHECK_WITH(read(p2h[0], &tok, 1), _ret == 1 && tok == 'Q');
		CHECK(close(p2h[0]));
		CHECK(close(h2p[1]));
		_exit(EXIT_SUCCESS);
	}
	TEST_SUCC(close(p2h[0]));
	TEST_SUCC(close(h2p[1]));

	char ack = 0;
	TEST_RES(read(h2p[0], &ack, 1), _ret == 1 && ack == '1');
	TEST_RES(probe_maps_with_caps(holder, 0, 0), _ret == EACCES);
	TEST_RES(probe_maps_with_caps(holder, sys_ptrace, sys_ptrace),
		 _ret == 0);

	TEST_RES(write(p2h[1], "G", 1), _ret == 1);
	TEST_RES(read(h2p[0], &ack, 1), _ret == 1 && ack == '2');
	TEST_RES(probe_maps_with_caps(holder, 0, 0), _ret == 0);

	TEST_RES(write(p2h[1], "Q", 1), _ret == 1);
	TEST_SUCC(close(p2h[1]));
	TEST_SUCC(close(h2p[0]));
	TEST_RES(wait_child_exit_zero(holder), _ret == 1);

	// 2. `execve` in a `CLONE_VM` child detaches dumpability when
	//    restoring `SUID_DUMP_USER` (1, readable binary), leaving the
	//    non-dumpable parent unaffected and vice versa.
	pid_t holder2 = TEST_SUCC(fork());
	if (holder2 == 0) {
		CHECK(prctl(PR_SET_DUMPABLE, 0UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		int go_pipe[2], p2c[2], c2p[2];
		CHECK(pipe(go_pipe));
		CHECK(pipe(p2c));
		CHECK(pipe(c2p));

		void *stack = CHECK_WITH(
			mmap(NULL, CLONE_STACK_SIZE, PROT_READ | PROT_WRITE,
			     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			_ret != MAP_FAILED);

		char env_rfd[64];
		char env_wfd[64];
		CHECK(snprintf(env_rfd, sizeof(env_rfd),
			       EXEC_SYNC_READ_FD_ENV "=%d", p2c[0]));
		CHECK(snprintf(env_wfd, sizeof(env_wfd),
			       EXEC_SYNC_WRITE_FD_ENV "=%d", c2p[1]));
		char *const argv[] = { "dumpable", NULL };
		char *const envp[] = {
			EXEC_EXPECT_ENV "=1",
			env_rfd,
			env_wfd,
			NULL,
		};

		struct clone_vm_exec_arg arg = {
			.go_rfd = go_pipe[0],
			.go_wfd = go_pipe[1],
			.close_fd0 = p2c[1],
			.close_fd1 = c2p[0],
			.pre_exec_expected = 0,
			.exec_path = "/proc/self/exe",
			.argv = argv,
			.envp = envp,
		};

		pid_t vm_exec = clone(clone_vm_exec_child,
				      (char *)stack + CLONE_STACK_SIZE,
				      CLONE_VM | SIGCHLD, &arg);
		if (vm_exec < 0)
			_exit(30);

		close(go_pipe[0]);
		close(p2c[0]);
		close(c2p[1]);

		char tok = 0;
		if (write(go_pipe[1], "S", 1) != 1)
			_exit(31);
		close(go_pipe[1]);
		if (read(c2p[0], &tok, 1) != 1 || tok != 'A')
			_exit(32);

		// Post-exec child now has its own address space and dumpable=1.
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		CHECK(prctl(PR_SET_DUMPABLE, 0UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		CHECK_WITH(write(p2c[1], "B", 1), _ret == 1);
		CHECK_WITH(wait_child_exit_zero(vm_exec), _ret == 1);
		CHECK(munmap(stack, CLONE_STACK_SIZE));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
		CHECK(close(p2c[1]));
		CHECK(close(c2p[0]));
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(holder2), _ret == 1);

	// 3. `execve` in a `CLONE_VM` child detaches dumpability when forcing
	//    `SUID_DUMP_DISABLE` (0, unreadable binary), leaving the dumpable
	//    parent unaffected.
	TEST_RES(copy_self_exe(HELPER_PATH, 0111), _ret == 0);

	pid_t holder3 = TEST_SUCC(fork());
	if (holder3 == 0) {
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		int go_pipe[2];
		CHECK(pipe(go_pipe));

		void *stack = CHECK_WITH(
			mmap(NULL, CLONE_STACK_SIZE, PROT_READ | PROT_WRITE,
			     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			_ret != MAP_FAILED);

		char *const argv[] = { "dumpable", NULL };
		char *const envp[] = { EXEC_EXPECT_ENV "=0", NULL };

		struct clone_vm_exec_arg arg = {
			.go_rfd = go_pipe[0],
			.go_wfd = go_pipe[1],
			.close_fd0 = -1,
			.close_fd1 = -1,
			.pre_exec_expected = 1,
			.exec_path = HELPER_PATH,
			.argv = argv,
			.envp = envp,
		};

		pid_t vm_exec = clone(clone_vm_exec_child,
				      (char *)stack + CLONE_STACK_SIZE,
				      CLONE_VM | SIGCHLD, &arg);
		if (vm_exec < 0)
			_exit(40);

		close(go_pipe[0]);
		if (write(go_pipe[1], "S", 1) != 1)
			_exit(41);
		close(go_pipe[1]);

		int status = 0;
		if (waitpid(vm_exec, &status, 0) != vm_exec)
			_exit(42);
		CHECK(munmap(stack, CLONE_STACK_SIZE));
		CHECK_WITH(WIFEXITED(status) &&
				   WEXITSTATUS(status) == EXIT_SUCCESS,
			   _ret == 1);
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(holder3), _ret == 1);
	TEST_SUCC(unlink(HELPER_PATH));
}
END_TEST()

FN_TEST(execve_cloexec_pidfd_getfd)
{
	SKIP_TEST_IF(geteuid() != 0);
	SKIP_TEST_IF(access("/proc/sys/kernel/yama/ptrace_scope", R_OK) == 0 &&
		     read_yama_scope() > YAMA_SCOPE_RELATIONAL);

	// Use a world-readable/executable helper copy so a non-root process can
	// execute it without gaining capabilities (keeping dumpable=1 after
	// execve).
	TEST_RES(copy_self_exe(HELPER_PATH, 0755), _ret == 0);

	// Non-dumpable process executing a normal readable binary:
	// `pidfd_getfd` gets `EPERM` before `execve`, then succeeds on an
	// inherited FD and gets `EBADF` on an `O_CLOEXEC` FD afterward.
	pid_t parent_probe = TEST_SUCC(fork());
	if (parent_probe == 0) {
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));

		int ready[2], p2c[2], c2p[2];
		CHECK(pipe(ready));
		CHECK(pipe(p2c));
		CHECK(pipe(c2p));

		pid_t target = CHECK(fork());
		if (target == 0) {
			CHECK(close(ready[0]));
			CHECK(close(p2c[1]));
			CHECK(close(c2p[0]));

			int tmp_fd = CHECK(open("/dev/null", O_RDONLY));
			CHECK_WITH(dup2(tmp_fd, CLOEXEC_TEST_FD),
				   _ret == CLOEXEC_TEST_FD);
			CHECK(fcntl(CLOEXEC_TEST_FD, F_SETFD, FD_CLOEXEC));
			CHECK_WITH(dup2(tmp_fd, KEEP_TEST_FD),
				   _ret == KEEP_TEST_FD);
			CHECK(close(tmp_fd));

			CHECK(prctl(PR_SET_DUMPABLE, 0UL));
			CHECK_WITH(write(ready[1], "R", 1), _ret == 1);

			char cmd = 0;
			CHECK_WITH(read(p2c[0], &cmd, 1),
				   _ret == 1 && cmd == 'E');
			CHECK(close(ready[1]));

			char env_rfd[64];
			char env_wfd[64];
			CHECK(snprintf(env_rfd, sizeof(env_rfd),
				       EXEC_SYNC_READ_FD_ENV "=%d", p2c[0]));
			CHECK(snprintf(env_wfd, sizeof(env_wfd),
				       EXEC_SYNC_WRITE_FD_ENV "=%d", c2p[1]));
			char *const argv[] = { "dumpable", NULL };
			char *const envp[] = {
				EXEC_EXPECT_ENV "=1",
				env_rfd,
				env_wfd,
				NULL,
			};
			CHECK(execve(HELPER_PATH, argv, envp));
		}
		CHECK(close(ready[1]));
		CHECK(close(p2c[0]));
		CHECK(close(c2p[1]));

		int pidfd = CHECK(syscall(SYS_pidfd_open, target, 0));

		char tok = 0;
		CHECK_WITH(read(ready[0], &tok, 1), _ret == 1 && tok == 'R');
		CHECK(close(ready[0]));

		CHECK_WITH(syscall(SYS_pidfd_getfd, pidfd, CLOEXEC_TEST_FD, 0),
			   _ret == -1 && errno == EPERM);
		CHECK_WITH(syscall(SYS_pidfd_getfd, pidfd, KEEP_TEST_FD, 0),
			   _ret == -1 && errno == EPERM);

		CHECK_WITH(write(p2c[1], "E", 1), _ret == 1);
		CHECK_WITH(read(c2p[0], &tok, 1), _ret == 1 && tok == 'A');

		int dup_fd =
			CHECK(syscall(SYS_pidfd_getfd, pidfd, KEEP_TEST_FD, 0));
		CHECK(close(dup_fd));
		CHECK_WITH(syscall(SYS_pidfd_getfd, pidfd, CLOEXEC_TEST_FD, 0),
			   _ret == -1 && errno == EBADF);

		CHECK_WITH(write(p2c[1], "B", 1), _ret == 1);
		CHECK(close(pidfd));
		CHECK(close(p2c[1]));
		CHECK(close(c2p[0]));
		CHECK_WITH(wait_child_exit_zero(target), _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(parent_probe), _ret == 1);
	TEST_SUCC(unlink(HELPER_PATH));
}
END_TEST()

FN_TEST(non_dumpable_ptrace_traceme)
{
	SKIP_TEST_IF(geteuid() != 0);
	SKIP_TEST_IF(access("/proc/sys/kernel/yama/ptrace_scope", R_OK) == 0 &&
		     read_yama_scope() > YAMA_SCOPE_RELATIONAL);

	const uint32_t net_admin = 1U << CAP_NET_ADMIN;
	struct __user_cap_data_struct cur_caps[2] = { 0 };
	read_cap_data(cur_caps);
	SKIP_TEST_IF((cur_caps[0].effective & net_admin) == 0 ||
		     (cur_caps[0].permitted & net_admin) == 0);

	// 1. A parent that drops root via `setgid`/`setuid` becomes
	//    non-dumpable and forks a child that inherits `dumpable == 0`;
	//    `PTRACE_TRACEME` must still succeed.
	pid_t parent1 = TEST_SUCC(fork());
	if (parent1 == 0) {
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);

		pid_t tracee = CHECK(fork());
		if (tracee == 0) {
			CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
			CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
			CHECK(raise(SIGSTOP));
			_exit(EXIT_SUCCESS);
		}

		int status = 0;
		CHECK_WITH(waitpid(tracee, &status, 0),
			   _ret == tracee && WIFSTOPPED(status) &&
				   WSTOPSIG(status) == SIGSTOP);
		CHECK(ptrace(PTRACE_CONT, tracee, 0, 0));
		CHECK_WITH(waitpid(tracee, &status, 0),
			   _ret == tracee && WIFEXITED(status) &&
				   WEXITSTATUS(status) == EXIT_SUCCESS);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(parent1), _ret == 1);

	// 2. An unprivileged child that explicitly sets `PR_SET_DUMPABLE(0)`
	//    can still volunteer for tracing via `PTRACE_TRACEME`.
	pid_t parent2 = TEST_SUCC(fork());
	if (parent2 == 0) {
		CHECK(setgid(TEST_GID));
		CHECK(setuid(TEST_UID));
		set_caps_lo(0, 0);
		CHECK(prctl(PR_SET_DUMPABLE, 1UL));
		CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 1);

		pid_t tracee = CHECK(fork());
		if (tracee == 0) {
			CHECK(prctl(PR_SET_DUMPABLE, 0UL));
			CHECK_WITH(prctl(PR_GET_DUMPABLE), _ret == 0);
			CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
			CHECK(raise(SIGSTOP));
			_exit(EXIT_SUCCESS);
		}

		int status = 0;
		CHECK_WITH(waitpid(tracee, &status, 0),
			   _ret == tracee && WIFSTOPPED(status) &&
				   WSTOPSIG(status) == SIGSTOP);
		CHECK(ptrace(PTRACE_CONT, tracee, 0, 0));
		CHECK_WITH(waitpid(tracee, &status, 0),
			   _ret == tracee && WIFEXITED(status) &&
				   WEXITSTATUS(status) == EXIT_SUCCESS);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(parent2), _ret == 1);

	// 3. `PTRACE_TRACEME` still enforces capability containment: if the
	//    child retains `CAP_NET_ADMIN` while the parent has dropped all
	//    capabilities, `PTRACE_TRACEME` must fail with `EPERM`.
	pid_t parent3 = TEST_SUCC(fork());
	if (parent3 == 0) {
		int c2p[2], p2c[2];
		CHECK(pipe(c2p));
		CHECK(pipe(p2c));

		pid_t tracee = CHECK(fork());
		if (tracee == 0) {
			CHECK(close(c2p[0]));
			CHECK(close(p2c[1]));

			set_caps_lo(net_admin, net_admin);
			CHECK_WITH(write(c2p[1], "R", 1), _ret == 1);
			CHECK(close(c2p[1]));

			char go = 0;
			CHECK_WITH(read(p2c[0], &go, 1),
				   _ret == 1 && go == 'G');
			CHECK(close(p2c[0]));

			CHECK_WITH(ptrace(PTRACE_TRACEME, 0, 0, 0),
				   _ret == -1 && errno == EPERM);
			_exit(EXIT_SUCCESS);
		}

		CHECK(close(c2p[1]));
		CHECK(close(p2c[0]));

		char ready = 0;
		CHECK_WITH(read(c2p[0], &ready, 1), _ret == 1 && ready == 'R');
		CHECK(close(c2p[0]));

		set_caps_lo(0, 0);
		CHECK_WITH(write(p2c[1], "G", 1), _ret == 1);
		CHECK(close(p2c[1]));

		CHECK_WITH(wait_child_exit_zero(tracee), _ret == 1);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(wait_child_exit_zero(parent3), _ret == 1);
}
END_TEST()
