// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/env.h"
#include <fcntl.h>
#include <linux/stat.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define RAMFS_TEST_FILE "./statx_btime_test_file"

static int fd = -1;

FN_SETUP(prepare)
{
	fs_enter_test_dir();
	fd = CHECK(open(RAMFS_TEST_FILE, O_CREAT | O_RDWR | O_TRUNC, 0644));
	CHECK_WITH(write(fd, "test", 4), _ret == 4);
}
END_SETUP()

FN_TEST(statx_btime_not_requested)
{
	struct statx stx;
	TEST_SUCC(syscall(SYS_statx, fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS,
			  &stx));
	TEST_RES((stx.stx_mask & STATX_BTIME) == 0, _ret);
}
END_TEST()

FN_TEST(statx_btime_ramfs)
{
	struct statx stx;
	TEST_SUCC(syscall(SYS_statx, fd, "", AT_EMPTY_PATH, STATX_BTIME, &stx));
	TEST_RES(stx.stx_btime.tv_sec == 0 && stx.stx_btime.tv_nsec == 0, _ret);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(close(fd));
	CHECK(unlink(RAMFS_TEST_FILE));
}
END_SETUP()
