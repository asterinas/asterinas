// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>

#include "../../common/capability.h"
#include "../../common/mount_namespace.h"
#include "../../common/test.h"

#define STACK_SIZE (1024 * 1024)

static int mkdir_if_absent(const char *pathname, mode_t mode)
{
	if (mkdir(pathname, mode) < 0 && errno != EEXIST)
		return -1;

	errno = 0;
	return 0;
}

FN_BEFORE_ALL(private_mount_tree)
{
	ASSERT_SUCC(isolate_mount_namespace());
}

// --- Test for unshare(CLONE_NEWNS) ---

#define UNSHARE_MNT "/mnt/unshare_test"
#define UNSHARE_FILE UNSHARE_MNT "/child.txt"

static int unshare_child_fn(void)
{
	ASSERT_SUCC(unshare(CLONE_NEWNS));

	// Mount a tmpfs in the new namespace. This should not be visible to the parent.
	ASSERT_SUCC(mount("ramfs_child", UNSHARE_MNT, "ramfs", 0, ""));

	int fd = ASSERT_SUCC(open(UNSHARE_FILE, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(access(UNSHARE_FILE, F_OK));

	ASSERT_SUCC(umount(UNSHARE_MNT));

	ASSERT_ERRNO(access(UNSHARE_FILE, F_OK), ENOENT);

	return 0;
}

FN_TEST(unshare_newns)
{
	// Setup
	ASSERT_SUCC(mkdir_if_absent("/mnt", 0755));
	ASSERT_SUCC(mkdir_if_absent(UNSHARE_MNT, 0755));

	ASSERT_ERRNO(access(UNSHARE_FILE, F_OK), ENOENT);

	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		exit(unshare_child_fn());
	} else {
		int status;
		ASSERT_RES(waitpid(pid, &status, 0),
			   _ret == pid && WIFEXITED(status) &&
				   WEXITSTATUS(status) == 0);
		// Verify that the child's mount operations were not visible to the parent.
		ASSERT_ERRNO(access(UNSHARE_FILE, F_OK), ENOENT);
	}

	// Teardown
	ASSERT_SUCC(rmdir(UNSHARE_MNT));
}

// --- Test for clone(CLONE_NEWNS) ---

#define CLONE_PARENT_MNT "/mnt/clone_parent"
#define CLONE_CHILD_MNT "/mnt/clone_child"
#define PARENT_FILE CLONE_PARENT_MNT "/parent.txt"
#define CHILD_FILE CLONE_CHILD_MNT "/child.txt"

static int clone_child_fn(void *arg)
{
	ASSERT_SUCC(access(PARENT_FILE, F_OK));

	ASSERT_SUCC(mount("ramfs_child", CLONE_CHILD_MNT, "ramfs", 0, ""));
	int fd = ASSERT_SUCC(open(CHILD_FILE, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(umount(CLONE_PARENT_MNT));

	// Verify parent's mount is gone from child's view.
	ASSERT_ERRNO(access(PARENT_FILE, F_OK), ENOENT);

	// Verify child's own mount is still present.
	ASSERT_SUCC(access(CHILD_FILE, F_OK));

	return 0;
}

FN_TEST(clone_newns)
{
	// Setup
	ASSERT_SUCC(mkdir_if_absent("/mnt", 0755));
	ASSERT_SUCC(mkdir_if_absent(CLONE_PARENT_MNT, 0755));
	ASSERT_SUCC(mkdir_if_absent(CLONE_CHILD_MNT, 0755));

	ASSERT_SUCC(mount("ramfs_parent", CLONE_PARENT_MNT, "ramfs", 0, ""));
	int fd = ASSERT_SUCC(open(PARENT_FILE, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	char *stack = malloc(STACK_SIZE);
	char *stack_top = stack + STACK_SIZE;

	pid_t pid = ASSERT_SUCC(
		clone(clone_child_fn, stack_top, CLONE_NEWNS | SIGCHLD, NULL));

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	// Parent's mount should be unaffected by child's umount.
	ASSERT_SUCC(access(PARENT_FILE, F_OK));
	// Child's mount should not be visible to the parent.
	ASSERT_ERRNO(access(CHILD_FILE, F_OK), ENOENT);

	// Teardown
	free(stack);
	ASSERT_SUCC(umount(CLONE_PARENT_MNT));
	ASSERT_SUCC(rmdir(CLONE_PARENT_MNT));
	ASSERT_SUCC(rmdir(CLONE_CHILD_MNT));
}

// --- Test for setns(CLONE_NEWNS) ---

#define SETNS_MNT "/mnt/setns_target"
#define SETNS_FILE SETNS_MNT "/target.txt"

// This function runs in a child process to set up a target namespace.
static int setns_target_fn(int pipe_write_fd)
{
	ASSERT_SUCC(unshare(CLONE_NEWNS));

	ASSERT_SUCC(mount("ramfs_target", SETNS_MNT, "ramfs", 0, ""));

	int fd = ASSERT_SUCC(open(SETNS_FILE, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	// Signal to the parent that setup is complete.
	char ok = 'K';
	ASSERT_SUCC(write(pipe_write_fd, &ok, 1));
	ASSERT_SUCC(close(pipe_write_fd));

	die_with_worker();
	pause();
	return 0;
}

static int setns_shared_fs_child_fn(void *arg)
{
	int pid_fd = *(int *)arg;

	ASSERT_ERRNO(setns(pid_fd, CLONE_NEWNS), EINVAL);

	return 0;
}

FN_TEST(setns_newns)
{
	// Setup
	ASSERT_SUCC(mkdir_if_absent("/mnt", 0755));
	ASSERT_SUCC(mkdir_if_absent(SETNS_MNT, 0755));

	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		exit(setns_target_fn(pipefd[1]));
	}

	ASSERT_SUCC(close(pipefd[1]));

	char buf[10];
	ASSERT_SUCC(read(pipefd[0], &buf, 1));
	ASSERT_SUCC(close(pipefd[0]));

	int pid_fd = ASSERT_SUCC(syscall(SYS_pidfd_open, child_pid, 0));

	// Switching into the child's UTS namespace will not change the CWD.
	ASSERT_SUCC(chdir("/mnt"));
	ASSERT_SUCC(setns(pid_fd, CLONE_NEWUTS));
	ASSERT(getcwd(buf, sizeof(buf)) != NULL && strcmp(buf, "/mnt") == 0);

	// Switching into the child's mount namespace will reset the CWD.
	ASSERT_SUCC(setns(pid_fd, CLONE_NEWNS));
	ASSERT(getcwd(buf, sizeof(buf)) != NULL && strcmp(buf, "/") == 0);

	ASSERT_SUCC(close(pid_fd));

	// Check if we can see the file created by the child in its namespace.
	ASSERT_SUCC(access(SETNS_FILE, F_OK));

	// Teardown
	ASSERT_SUCC(kill(child_pid, SIGKILL));
	ASSERT_SUCC(waitpid(child_pid, NULL, 0));

	ASSERT_SUCC(umount(SETNS_MNT));
	ASSERT_SUCC(rmdir(SETNS_MNT));
}

FN_TEST(setns_newns_from_ns_file)
{
	// Setup
	ASSERT_SUCC(mkdir_if_absent("/mnt", 0755));
	ASSERT_SUCC(mkdir_if_absent(SETNS_MNT, 0755));
	int initial_mnt_ns_fd =
		ASSERT_SUCC(open("/proc/self/ns/mnt", O_RDONLY));

	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		exit(setns_target_fn(pipefd[1]));
	}

	ASSERT_SUCC(close(pipefd[1]));

	char ok;
	ASSERT_RES(read(pipefd[0], &ok, 1), _ret == 1 && ok == 'K');
	ASSERT_SUCC(close(pipefd[0]));

	char buf[64];
	snprintf(buf, sizeof(buf), "/proc/%d/ns/mnt", child_pid);
	int ns_fd = ASSERT_SUCC(open(buf, O_RDONLY));

	ASSERT_SUCC(chdir("/mnt"));
	ASSERT_SUCC(setns(ns_fd, CLONE_NEWNS));
	ASSERT(getcwd(buf, sizeof(buf)) != NULL && strcmp(buf, "/") == 0);

	ASSERT_SUCC(close(ns_fd));

	// Check if we can see the file created by the child in its namespace.
	ASSERT_SUCC(access(SETNS_FILE, F_OK));

	// Teardown
	ASSERT_SUCC(kill(child_pid, SIGKILL));
	ASSERT_SUCC(waitpid(child_pid, NULL, 0));

	ASSERT_SUCC(umount(SETNS_MNT));
	ASSERT_SUCC(setns(initial_mnt_ns_fd, CLONE_NEWNS));
	ASSERT_SUCC(close(initial_mnt_ns_fd));
	ASSERT_SUCC(rmdir(SETNS_MNT));
}

FN_TEST(setns_newns_rejects_shared_fs)
{
	// Setup
	ASSERT_SUCC(mkdir_if_absent("/mnt", 0755));
	ASSERT_SUCC(mkdir_if_absent(SETNS_MNT, 0755));

	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		exit(setns_target_fn(pipefd[1]));
	}

	ASSERT_SUCC(close(pipefd[1]));

	char ok;
	ASSERT_RES(read(pipefd[0], &ok, 1), _ret == 1 && ok == 'K');
	ASSERT_SUCC(close(pipefd[0]));

	int pid_fd = ASSERT_SUCC(syscall(SYS_pidfd_open, child_pid, 0));

	char *stack = malloc(STACK_SIZE);
	ASSERT(stack != NULL);
	char *stack_top = stack + STACK_SIZE;
	pid_t test_pid = ASSERT_SUCC(clone(setns_shared_fs_child_fn, stack_top,
					   CLONE_FS | SIGCHLD, &pid_fd));

	int status;
	ASSERT_RES(waitpid(test_pid, &status, 0),
		   _ret == test_pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);

	ASSERT_SUCC(close(pid_fd));

	// Teardown
	free(stack);
	ASSERT_SUCC(kill(child_pid, SIGKILL));
	ASSERT_SUCC(waitpid(child_pid, NULL, 0));

	ASSERT_SUCC(rmdir(SETNS_MNT));
}

static int exit_child_fn(void *arg)
{
	return 0;
}

// Verifies that a thread releases its filesystem information when exiting.
//
// This results in a user-visible difference in syscall behavior because
// `setns(CLONE_NS)` requires the filesystem information to be unshared.
//
// This also ensures that the filesystem-related state is properly dropped
// when the thread exits, preventing dropping them in the wrong context
// (e.g., <https://github.com/asterinas/asterinas/issues/4192> and
// <https://github.com/asterinas/asterinas/issues/4212>).
FN_TEST(setns_newns_after_shared_fs_exits)
{
	// Setup
	ASSERT_SUCC(mkdir_if_absent("/mnt", 0755));
	ASSERT_SUCC(mkdir_if_absent(SETNS_MNT, 0755));
	int initial_mnt_ns_fd =
		ASSERT_SUCC(open("/proc/self/ns/mnt", O_RDONLY));

	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		exit(setns_target_fn(pipefd[1]));
	}

	ASSERT_SUCC(close(pipefd[1]));

	char ok;
	ASSERT_RES(read(pipefd[0], &ok, 1), _ret == 1 && ok == 'K');
	ASSERT_SUCC(close(pipefd[0]));

	int pid_fd = ASSERT_SUCC(syscall(SYS_pidfd_open, child_pid, 0));

	char *stack = malloc(STACK_SIZE);
	ASSERT(stack != NULL);
	char *stack_top = stack + STACK_SIZE;
	pid_t test_pid = ASSERT_SUCC(
		clone(exit_child_fn, stack_top, CLONE_FS | SIGCHLD, NULL));

	// An exited child no longer shares the filesystem information, even if
	// it has not been reaped.
	ASSERT_SUCC(waitid(P_PID, test_pid, NULL, WEXITED | WNOWAIT));
	ASSERT_SUCC(setns(pid_fd, CLONE_NEWNS));
	ASSERT_SUCC(setns(initial_mnt_ns_fd, CLONE_NEWNS));

	int status;
	ASSERT_RES(waitpid(test_pid, &status, 0),
		   _ret == test_pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);

	ASSERT_SUCC(close(pid_fd));
	ASSERT_SUCC(close(initial_mnt_ns_fd));

	// Teardown
	free(stack);
	ASSERT_SUCC(kill(child_pid, SIGKILL));
	ASSERT_SUCC(waitpid(child_pid, NULL, 0));

	ASSERT_SUCC(rmdir(SETNS_MNT));
}

FN_TEST(setns_newns_requires_cap_sys_chroot)
{
	// Setup
	ASSERT_SUCC(mkdir_if_absent("/mnt", 0755));
	ASSERT_SUCC(mkdir_if_absent(SETNS_MNT, 0755));

	int pipefd[2];
	ASSERT_SUCC(pipe(pipefd));

	pid_t child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		ASSERT_SUCC(close(pipefd[0]));
		exit(setns_target_fn(pipefd[1]));
	}

	ASSERT_SUCC(close(pipefd[1]));

	char ok;
	ASSERT_RES(read(pipefd[0], &ok, 1), _ret == 1 && ok == 'K');
	ASSERT_SUCC(close(pipefd[0]));

	int pid_fd = ASSERT_SUCC(syscall(SYS_pidfd_open, child_pid, 0));

	pid_t test_pid = ASSERT_SUCC(fork());
	if (test_pid == 0) {
		drop_capability(CAP_SYS_CHROOT);
		ASSERT_ERRNO(setns(pid_fd, CLONE_NEWNS), EPERM);
		exit(0);
	}

	int status;
	ASSERT_RES(waitpid(test_pid, &status, 0),
		   _ret == test_pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);

	ASSERT_SUCC(close(pid_fd));

	// Teardown
	ASSERT_SUCC(kill(child_pid, SIGKILL));
	ASSERT_SUCC(waitpid(child_pid, NULL, 0));

	ASSERT_SUCC(rmdir(SETNS_MNT));
}

#define COMPLEX_BASE "/test0"
#define COMPLEX_CONTENT "/test0/content"
#define COMPLEX_FILE "/test0/content/hello.txt"

FN_TEST(complex_mount_tree_unshare)
{
	// Setup: Create directory structure
	ASSERT_SUCC(mkdir_if_absent(COMPLEX_BASE, 0755));

	// Mount tmpfs on test0 (first layer)
	ASSERT_SUCC(mount("none", COMPLEX_BASE, "tmpfs", 0, ""));

	// Mount tmpfs on test0 again (second layer, stacked mount)
	ASSERT_SUCC(mount("none", COMPLEX_BASE, "tmpfs", 0, ""));

	// Recreate content directory on the new mount
	ASSERT_SUCC(mkdir(COMPLEX_CONTENT, 0755));

	// Mount tmpfs on test0/content (third layer)
	ASSERT_SUCC(mount("none", COMPLEX_CONTENT, "tmpfs", 0, ""));

	// Create file with content
	int fd = ASSERT_SUCC(open(COMPLEX_FILE, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(write(fd, "hello world\n", 12));
	ASSERT_SUCC(close(fd));

	// Verify file exists in parent
	ASSERT_SUCC(access(COMPLEX_FILE, F_OK));

	// Fork and unshare in child
	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		ASSERT_SUCC(unshare(CLONE_NEWNS));

		// Try to read the file created in the parent's mount tree
		int fd = ASSERT_SUCC(open(COMPLEX_FILE, O_RDONLY));

		char buf[32] = { 0 };
		ASSERT_SUCC(read(fd, buf, sizeof(buf) - 1));
		ASSERT_SUCC(close(fd));

		// Verify the content
		ASSERT(strcmp(buf, "hello world\n") == 0);

		// Verify we can still access the nested mount structure
		ASSERT_SUCC(access(COMPLEX_CONTENT, F_OK));
		ASSERT_SUCC(access(COMPLEX_BASE, F_OK));

		exit(0);
	} else {
		int status;
		ASSERT_RES(waitpid(pid, &status, 0),
			   _ret == pid && WIFEXITED(status) &&
				   WEXITSTATUS(status) == 0);

		// Verify parent's mount tree is unchanged
		ASSERT_SUCC(access(COMPLEX_FILE, F_OK));

		// Teardown: Unmount in reverse order
		ASSERT_SUCC(umount(COMPLEX_CONTENT));
		ASSERT_SUCC(rmdir(COMPLEX_CONTENT));
		ASSERT_SUCC(umount(COMPLEX_BASE));
		ASSERT_SUCC(umount(COMPLEX_BASE));
		ASSERT_SUCC(rmdir(COMPLEX_BASE));
	}
}
