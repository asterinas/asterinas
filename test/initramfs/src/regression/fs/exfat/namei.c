// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <stdbool.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define BASE_DIR "/exfat/namei"
#define FILE_A BASE_DIR "/a"
#define FILE_B BASE_DIR "/b"
#define SUB_DIR BASE_DIR "/dir"

static bool ts_eq(struct timespec a, struct timespec b)
{
	return a.tv_sec == b.tv_sec && a.tv_nsec == b.tv_nsec;
}

static bool ts_gt(struct timespec a, struct timespec b)
{
	return a.tv_sec > b.tv_sec ||
	       (a.tv_sec == b.tv_sec && a.tv_nsec > b.tv_nsec);
}

static bool only_mtime_ctime_changed(const struct stat *old,
				     const struct stat *new)
{
	return ts_eq(new->st_atim, old->st_atim) &&
	       ts_gt(new->st_mtim, old->st_mtim) &&
	       ts_gt(new->st_ctim, old->st_ctim);
}

FN_SETUP(init)
{
	int fd;

	CHECK(mkdir(BASE_DIR, 0755));
	fd = CHECK(creat(FILE_A, 0644));
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(namespace_changes_update_only_parent_mtime_ctime)
{
	struct stat old, new;
	int fd;

	TEST_SUCC(stat(BASE_DIR, &old));
	sleep(1);
	fd = TEST_SUCC(creat(FILE_B, 0644));
	TEST_SUCC(close(fd));
	TEST_RES(stat(BASE_DIR, &new), only_mtime_ctime_changed(&old, &new));

	old = new;
	sleep(1);
	TEST_SUCC(mkdir(SUB_DIR, 0755));
	TEST_RES(stat(BASE_DIR, &new), only_mtime_ctime_changed(&old, &new));

	old = new;
	sleep(1);
	TEST_SUCC(rename(FILE_B, SUB_DIR "/b"));
	TEST_RES(stat(BASE_DIR, &new), only_mtime_ctime_changed(&old, &new));

	TEST_SUCC(unlink(SUB_DIR "/b"));
	TEST_SUCC(rmdir(SUB_DIR));
}
END_TEST()

FN_TEST(lookup_does_not_update_dir_atime)
{
	struct stat old, new;

	TEST_SUCC(umount("/exfat"));
	TEST_SUCC(mount("/dev/vdb", "/exfat", "exfat", 0, NULL));
	TEST_SUCC(stat(BASE_DIR, &old));
	sleep(1);
	TEST_SUCC(access(FILE_A, F_OK));
	TEST_RES(stat(BASE_DIR, &new), ts_eq(new.st_atim, old.st_atim));
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(FILE_A));
	CHECK(rmdir(BASE_DIR));
}
END_SETUP()
