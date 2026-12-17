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

/* Padding depth used by the boundary test below. */
#define BOUNDARY_PAD_DEPTH 20
/* strlen(DEEP_PATH_BASE) + BOUNDARY_PAD_DEPTH * (DEEP_DIR_NAME_LEN + 1) = 4039. */
#define BOUNDARY_PAD_LEN 4039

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

FN_TEST(getcwd_pathmax_boundary)
{
	char dir_name[DEEP_DIR_NAME_LEN + 1];
	memset(dir_name, 'a', DEEP_DIR_NAME_LEN);
	dir_name[DEEP_DIR_NAME_LEN] = '\0';

	char edge_name[56 + 1];

	int dir_fds[BOUNDARY_PAD_DEPTH + 1];

	ensure_dir(DEEP_PATH_BASE);
	CHECK(chdir(DEEP_PATH_BASE));
	dir_fds[0] = CHECK(open(".", O_RDONLY | O_DIRECTORY));

	/*
	 * strlen(DEEP_PATH_BASE) is 19, so the CWD is now 19 +
	 * BOUNDARY_PAD_DEPTH * (DEEP_DIR_NAME_LEN + 1) = BOUNDARY_PAD_LEN
	 * (4039) bytes long.
	 */
	for (int i = 0; i < BOUNDARY_PAD_DEPTH; i++) {
		CHECK(mkdir(dir_name, 0755));
		CHECK(chdir(dir_name));
		dir_fds[i + 1] = CHECK(open(".", O_RDONLY | O_DIRECTORY));
	}

	char buf[PATH_MAX * 2];

	/* Guard the arithmetic above against future base-path changes. */
	CHECK_WITH(syscall(SYS_getcwd, buf, sizeof(buf)),
		   strlen(buf) == BOUNDARY_PAD_LEN);

	/*
	 * 4039 + (55 + 1) = 4095: the longest path that still fits in
	 * PATH_MAX bytes including the terminating NUL, so getcwd succeeds.
	 */
	memset(edge_name, 'b', 55);
	edge_name[55] = '\0';
	CHECK(mkdir(edge_name, 0755));
	CHECK(chdir(edge_name));
	TEST_RES(syscall(SYS_getcwd, buf, sizeof(buf)), strlen(buf) == 4095);
	CHECK(chdir(".."));
	CHECK(rmdir(edge_name));

	/*
	 * 4039 + (56 + 1) = 4096: one byte too long, the terminating NUL
	 * would exceed PATH_MAX, so getcwd fails with ENAMETOOLONG.
	 */
	memset(edge_name, 'c', 56);
	edge_name[56] = '\0';
	CHECK(mkdir(edge_name, 0755));
	CHECK(chdir(edge_name));
	TEST_ERRNO(syscall(SYS_getcwd, buf, sizeof(buf)), ENAMETOOLONG);
	CHECK(chdir("/"));

	CHECK(unlinkat(dir_fds[BOUNDARY_PAD_DEPTH], edge_name, AT_REMOVEDIR));
	for (int i = BOUNDARY_PAD_DEPTH - 1; i >= 0; i--) {
		CHECK(unlinkat(dir_fds[i], dir_name, AT_REMOVEDIR));
		CHECK(close(dir_fds[i + 1]));
	}
	CHECK(close(dir_fds[0]));
	TEST_SUCC(rmdir(DEEP_PATH_BASE));
}
END_TEST()
