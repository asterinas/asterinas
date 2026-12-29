// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <stdbool.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/exfat/file_io"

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
	int fd = CHECK(creat(TEST_FILE, 0644));
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(write_updates_only_mtime_ctime)
{
	struct stat old, new;
	int fd = TEST_SUCC(open(TEST_FILE, O_WRONLY));

	TEST_SUCC(fstat(fd, &old));
	sleep(1);
	TEST_RES(write(fd, "abc", 3), _ret == 3);
	TEST_RES(fstat(fd, &new), only_mtime_ctime_changed(&old, &new));
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(truncate_updates_mtime_ctime)
{
	struct stat old, new;
	int fd;

	TEST_SUCC(stat(TEST_FILE, &old));
	sleep(1);
	TEST_SUCC(truncate(TEST_FILE, old.st_size));
	TEST_RES(stat(TEST_FILE, &new), only_mtime_ctime_changed(&old, &new));

	old = new;
	sleep(1);
	fd = TEST_SUCC(open(TEST_FILE, O_WRONLY));
	TEST_SUCC(ftruncate(fd, old.st_size - 1));
	TEST_RES(fstat(fd, &new), only_mtime_ctime_changed(&old, &new));
	TEST_SUCC(close(fd));

	old = new;
	sleep(1);
	fd = TEST_SUCC(open(TEST_FILE, O_WRONLY | O_TRUNC));
	TEST_RES(fstat(fd, &new), only_mtime_ctime_changed(&old, &new));
	TEST_SUCC(close(fd));
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(TEST_FILE));
}
END_SETUP()
