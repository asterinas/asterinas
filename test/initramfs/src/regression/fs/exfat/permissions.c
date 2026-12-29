// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <stdbool.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/exfat/permissions"

static bool ts_gt(struct timespec a, struct timespec b)
{
	return a.tv_sec > b.tv_sec ||
	       (a.tv_sec == b.tv_sec && a.tv_nsec > b.tv_nsec);
}

FN_SETUP(init)
{
	int fd = CHECK(creat(TEST_FILE, 0644));
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(chmod_chown_update_ctime)
{
	struct stat old, new;

	TEST_SUCC(stat(TEST_FILE, &old));
	sleep(1);
	TEST_SUCC(chmod(TEST_FILE, old.st_mode & 07777));
	TEST_RES(stat(TEST_FILE, &new), ts_gt(new.st_ctim, old.st_ctim));

	old = new;
	sleep(1);
	TEST_SUCC(chown(TEST_FILE, old.st_uid, old.st_gid));
	TEST_RES(stat(TEST_FILE, &new), ts_gt(new.st_ctim, old.st_ctim));
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(TEST_FILE));
}
END_SETUP()
