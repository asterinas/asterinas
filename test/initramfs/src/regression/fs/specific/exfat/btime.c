// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/env.h"
#include <fcntl.h>
#include <linux/stat.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define EXFAT_TEST_FILE "./statx_btime_test_file"
#define EXFAT_TEST_FILE_NOT_REQ "./statx_btime_test_file_not_req"

FN_SETUP(prepare)
{
	fs_enter_test_dir();
}
END_SETUP()

FN_TEST(exfat_statx_btime_not_requested)
{
	struct statx stx;
	int test_fd = TEST_SUCC(open(EXFAT_TEST_FILE_NOT_REQ,
				     O_CREAT | O_TRUNC | O_RDWR, 0644));
	TEST_SUCC(syscall(SYS_statx, test_fd, "", AT_EMPTY_PATH,
			  STATX_BASIC_STATS, &stx));
	// exfat supports birth time, so `STATX_BTIME` should be set even if not requested
	TEST_RES((stx.stx_mask & STATX_BTIME) != 0, _ret);
	TEST_SUCC(close(test_fd));
}
END_TEST()

FN_TEST(exfat_statx_reports_birth_time)
{
	struct statx stx;
	struct timespec before_create;
	struct timespec after_create;

	TEST_SUCC(clock_gettime(CLOCK_REALTIME, &before_create));
	int test_fd = TEST_SUCC(
		open(EXFAT_TEST_FILE, O_CREAT | O_TRUNC | O_RDWR, 0644));
	TEST_SUCC(clock_gettime(CLOCK_REALTIME, &after_create));

	memset(&stx, 0, sizeof(stx));
	TEST_RES(write(test_fd, "test", 4), _ret == 4);
	TEST_SUCC(syscall(SYS_statx, test_fd, "", AT_EMPTY_PATH, STATX_BTIME,
			  &stx));
	TEST_RES((stx.stx_mask & STATX_BTIME) != 0, _ret);
	TEST_RES(stx.stx_btime.tv_sec != 0 || stx.stx_btime.tv_nsec != 0, _ret);
	// Verify that the birth time is within the time window around file creation
	TEST_RES(stx.stx_btime.tv_sec >= before_create.tv_sec - 1, _ret);
	TEST_RES(stx.stx_btime.tv_sec <= after_create.tv_sec + 1, _ret);

	TEST_SUCC(close(test_fd));
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK_WITH(unlink(EXFAT_TEST_FILE), _ret == 0 || errno == ENOENT);
	CHECK_WITH(unlink(EXFAT_TEST_FILE_NOT_REQ),
		   _ret == 0 || errno == ENOENT);
}
END_SETUP()
