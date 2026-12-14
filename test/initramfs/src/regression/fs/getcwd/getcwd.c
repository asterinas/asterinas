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

#define DEEP_PATH_BASE "/tmp/getcwd_pathmax"
#define DEEP_DIR_NAME_LEN 200
#define DEEP_DIR_DEPTH 25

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

FN_TEST(getcwd_long_path_returns_enametoolong)
{
	char dir_name[DEEP_DIR_NAME_LEN + 1];
	memset(dir_name, 'a', DEEP_DIR_NAME_LEN);
	dir_name[DEEP_DIR_NAME_LEN] = '\0';

	int dir_fds[DEEP_DIR_DEPTH + 1];

	ensure_dir(DEEP_PATH_BASE);
	CHECK(chdir(DEEP_PATH_BASE));
	dir_fds[0] = CHECK(open(".", O_RDONLY | O_DIRECTORY));

	/*
	 * The resulting path is longer than PATH_MAX:
	 * strlen(DEEP_PATH_BASE) + DEEP_DIR_DEPTH * (1 + DEEP_DIR_NAME_LEN) > 4096.
	 */
	for (int i = 0; i < DEEP_DIR_DEPTH; i++) {
		CHECK(mkdir(dir_name, 0755));
		CHECK(chdir(dir_name));
		dir_fds[i + 1] = CHECK(open(".", O_RDONLY | O_DIRECTORY));
	}

	char buf[PATH_MAX * 2];
	TEST_ERRNO(syscall(SYS_getcwd, buf, sizeof(buf)), ENAMETOOLONG);
	TEST_ERRNO(syscall(SYS_getcwd, buf, 1), ENAMETOOLONG);

	CHECK(chdir("/"));

	for (int i = DEEP_DIR_DEPTH - 1; i >= 0; i--) {
		CHECK(unlinkat(dir_fds[i], dir_name, AT_REMOVEDIR));
		CHECK(close(dir_fds[i + 1]));
	}
	CHECK(close(dir_fds[0]));
	TEST_SUCC(rmdir(DEEP_PATH_BASE));
}
END_TEST()
