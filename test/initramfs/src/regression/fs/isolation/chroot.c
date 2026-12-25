// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <dirent.h>
#include <fcntl.h>
#include <limits.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/by_subsystem/capability.h"

FN_BEFORE_ALL(create_chroot_env)
{
	// Create chroot target structure
	ASSERT_RES(mkdir("/foo", 0755), _ret >= 0 || errno == EEXIST);
	ASSERT_RES(mkdir("/foo/proc", 0755), _ret >= 0 || errno == EEXIST);
	ASSERT_RES(mkdir("/foo/nix", 0755), _ret >= 0 || errno == EEXIST);

	// Perform bind mounts
	ASSERT_SUCC(mount("proc", "/foo/proc", "proc", 0, ""));
	ASSERT_SUCC(mount("/nix", "/foo/nix", NULL, MS_BIND, NULL));
}

// Helper function to check if a directory does NOT contain a specific entry
static int dir_not_contains(const char *path, const char *entry_name)
{
	DIR *dir = ASSERT_SUCC(opendir(path));
	struct dirent *entry;
	while ((entry = readdir(dir)) != NULL) {
		if (strcmp(entry->d_name, entry_name) == 0) {
			ASSERT_SUCC(closedir(dir));
			return -1; // Found the entry, which means failure
		}
	}
	ASSERT_SUCC(closedir(dir));
	return 0; // Entry not found, success
}

// Helper function to read a file and check for a substring
static int file_contains(const char *filepath, const char *substring)
{
	int fd = ASSERT_SUCC(open(filepath, O_RDONLY));
	char buf[4096] = { 0 };
	ASSERT_SUCC(read(fd, buf, sizeof(buf) - 1));
	ASSERT_SUCC(close(fd));
	return strstr(buf, substring) != NULL ? 0 : -1;
}

// Macro to wait for a child process and check its exit status
#define WAIT_AND_CHECK_CHILD(pid)                              \
	do {                                                   \
		int status;                                    \
		ASSERT_RES(waitpid(pid, &status, 0),           \
			   _ret == pid && WIFEXITED(status) && \
				   WEXITSTATUS(status) == 0);  \
	} while (0)

FN_TEST(chroot_requires_cap_sys_chroot)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		drop_capability(CAP_SYS_CHROOT);
		ASSERT_RES(chroot("/foo"), _ret == -1 && errno == EPERM);

		exit(EXIT_SUCCESS);
	} else {
		WAIT_AND_CHECK_CHILD(pid);
	}
}

FN_TEST(chroot_getcwd)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(chroot("/foo"));
		ASSERT_SUCC(chdir("/"));

		char cwd[PATH_MAX];
		ASSERT_RES(getcwd(cwd, sizeof(cwd)), strcmp(cwd, "/") == 0);

		exit(EXIT_SUCCESS);
	} else {
		WAIT_AND_CHECK_CHILD(pid);
	}
}

FN_TEST(chroot_chdir)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(chroot("/foo"));
		ASSERT_SUCC(chdir("/"));
		ASSERT_SUCC(chdir(".."));

		// Verify we can't see 'foo' directory
		ASSERT_SUCC(dir_not_contains(".", "foo"));

		// Verify we are still at root
		char cwd[PATH_MAX];
		ASSERT_RES(getcwd(cwd, sizeof(cwd)), strcmp(cwd, "/") == 0);

		exit(EXIT_SUCCESS);
	} else {
		WAIT_AND_CHECK_CHILD(pid);
	}
}

FN_TEST(chroot_mountinfo)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(chroot("/foo"));
		ASSERT_SUCC(chdir("/"));

		ASSERT_SUCC(file_contains("/proc/self/mountinfo", "/nix /nix"));

		exit(EXIT_SUCCESS);
	} else {
		WAIT_AND_CHECK_CHILD(pid);
	}
}

FN_TEST(chroot_fd_escape)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		int pre_chroot_fd =
			ASSERT_SUCC(open("/test", O_RDONLY | O_DIRECTORY));

		ASSERT_SUCC(chroot("/foo"));
		ASSERT_SUCC(chdir("/"));

		// Use fchdir to go to the pre-chroot /test directory
		ASSERT_SUCC(syscall(SYS_fchdir, pre_chroot_fd));

		// Now getcwd should add "(unreachable)" prefix because we're outside the chroot jail
		char cwd[PATH_MAX];
		ASSERT_RES(syscall(SYS_getcwd, cwd, sizeof(cwd)),
			   strcmp(cwd, "(unreachable)/test") == 0);

		// But we should be able to see 'foo' directory by listing parent
		ASSERT_SUCC(chdir(".."));
		ASSERT_RES(dir_not_contains(".", "foo"), _ret == -1);

		ASSERT_SUCC(close(pre_chroot_fd));
		exit(EXIT_SUCCESS);
	} else {
		WAIT_AND_CHECK_CHILD(pid);
	}
}

FN_AFTER_ALL(cleanup_chroot_env)
{
	ASSERT_SUCC(umount("/foo/proc"));
	ASSERT_SUCC(umount("/foo/nix"));
	ASSERT_SUCC(rmdir("/foo/proc"));
	ASSERT_SUCC(rmdir("/foo/nix"));
	ASSERT_SUCC(rmdir("/foo"));
}
