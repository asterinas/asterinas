// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <sched.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

#define PARENT_MOUNT "/tmp/getcwd_parent"
#define CHILD_MOUNT "/tmp/getcwd_parent/child"
#define CWD_PATH "/tmp/getcwd_parent/child/cwd"
#define UNREACHABLE_PREFIX "(unreachable)"

static void ensure_dir(const char *path)
{
	CHECK_WITH(mkdir(path, 0755), _ret == 0 || errno == EEXIST);
}

FN_TEST(getcwd_small_buffer_returns_erange)
{
	char small[1];
	TEST_ERRNO(getcwd(small, 1), ERANGE);
}
END_TEST()

FN_TEST(getcwd_after_detaching_parent_with_child)
{
	TEST_SUCC(unshare(CLONE_NEWNS));

	ensure_dir(PARENT_MOUNT);
	TEST_SUCC(mount("none", PARENT_MOUNT, "tmpfs", 0, NULL));
	ensure_dir(CHILD_MOUNT);
	TEST_SUCC(mount("none", CHILD_MOUNT, "tmpfs", 0, NULL));
	ensure_dir(CWD_PATH);
	TEST_SUCC(chdir(CWD_PATH));

	TEST_SUCC(umount2(PARENT_MOUNT, MNT_DETACH));

	char cwd[PATH_MAX];
	TEST_RES(syscall(SYS_getcwd, cwd, sizeof(cwd)),
		 strncmp(cwd, UNREACHABLE_PREFIX, strlen(UNREACHABLE_PREFIX)) ==
			 0);

	TEST_SUCC(chdir("/"));
	TEST_SUCC(rmdir(PARENT_MOUNT));
}
END_TEST()

FN_TEST(getcwd_after_unshare_with_detached_mount)
{
	int fs_fd = TEST_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL, NULL,
			  0));
	int mount_fd = TEST_SUCC(syscall(SYS_fsmount, fs_fd, 0, 0));
	TEST_SUCC(close(fs_fd));

	int dir_fd = TEST_SUCC(openat(mount_fd, ".", O_RDONLY | O_DIRECTORY));
	TEST_SUCC(fchdir(dir_fd));
	TEST_SUCC(unshare(CLONE_NEWNS));

	// The detached mount has no parent, but its root is still outside
	// the new namespace's mount tree.
	static const char expected[] = UNREACHABLE_PREFIX "/";
	char cwd[sizeof(expected)];
	memset(cwd, 0xff, sizeof(cwd));
	TEST_RES(syscall(SYS_getcwd, cwd, sizeof(cwd)),
		 _ret == sizeof(expected));
	TEST_RES(memcmp(cwd, expected, sizeof(expected)), _ret == 0);

	TEST_SUCC(chdir("/"));
	TEST_SUCC(close(dir_fd));
	TEST_SUCC(close(mount_fd));
}
END_TEST()
