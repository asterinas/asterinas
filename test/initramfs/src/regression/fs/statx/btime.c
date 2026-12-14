// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <linux/stat.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#include "../../common/test.h"
#include "../../common/by_subsystem/block.h"

#define RAMFS_MOUNT_POINT "/tmp/statx_btime_ramfs"
#define RAMFS_TEST_FILE RAMFS_MOUNT_POINT "/statx_btime_test_file"

#define EXFAT_MOUNT_POINT "/tmp/statx_btime_exfat"
#define EXFAT_TEST_FILE EXFAT_MOUNT_POINT "/statx_btime_test_file"
#define EXFAT_TEST_FILE_NOT_REQ \
	EXFAT_MOUNT_POINT "/statx_btime_test_file_not_req"

static int blk_fd = -1;
static int fd = -1;

FN_BEFORE_ALL(prepare)
{
	ASSERT_RES(mkdir(RAMFS_MOUNT_POINT, 0755),
		   _ret == 0 || errno == EEXIST);
	ASSERT_SUCC(mount("none", RAMFS_MOUNT_POINT, "ramfs", 0, NULL));

	fd = ASSERT_SUCC(
		open(RAMFS_TEST_FILE, O_CREAT | O_RDWR | O_TRUNC, 0644));
	ASSERT_SUCC(write(fd, "test", 4));

	ASSERT_RES(mkdir(EXFAT_MOUNT_POINT, 0755),
		   _ret == 0 || errno == EEXIST);
	blk_fd = ASSERT_SUCC(open_block_device(BLOCK_VDB_EXFAT));
	ASSERT_SUCC(mount_block_device(blk_fd, EXFAT_MOUNT_POINT, "exfat", 0));
}

FN_TEST(statx_btime_not_requested)
{
	struct statx stx;
	ASSERT_SUCC(syscall(SYS_statx, fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS,
			    &stx));
	ASSERT_RES((stx.stx_mask & STATX_BTIME) == 0, _ret);
}

FN_TEST(statx_btime_ramfs)
{
	struct statx stx;
	ASSERT_SUCC(
		syscall(SYS_statx, fd, "", AT_EMPTY_PATH, STATX_BTIME, &stx));
	ASSERT_RES(stx.stx_btime.tv_sec == 0 && stx.stx_btime.tv_nsec == 0,
		   _ret);
}

FN_TEST(exfat_statx_btime_not_requested)
{
	struct statx stx;
	int test_fd = ASSERT_SUCC(open(EXFAT_TEST_FILE_NOT_REQ,
				       O_CREAT | O_TRUNC | O_RDWR, 0644));
	ASSERT_SUCC(syscall(SYS_statx, test_fd, "", AT_EMPTY_PATH,
			    STATX_BASIC_STATS, &stx));
	// exfat supports birth time, so `STATX_BTIME` should be set even if not requested
	ASSERT_RES((stx.stx_mask & STATX_BTIME) != 0, _ret);
	ASSERT_SUCC(close(test_fd));
}

FN_TEST(exfat_statx_reports_birth_time)
{
	struct statx stx;
	struct timespec before_create;
	struct timespec after_create;

	ASSERT_SUCC(clock_gettime(CLOCK_REALTIME, &before_create));
	int test_fd = ASSERT_SUCC(
		open(EXFAT_TEST_FILE, O_CREAT | O_TRUNC | O_RDWR, 0644));
	ASSERT_SUCC(clock_gettime(CLOCK_REALTIME, &after_create));

	memset(&stx, 0, sizeof(stx));
	ASSERT_RES(write(test_fd, "test", 4), _ret == 4);
	ASSERT_SUCC(syscall(SYS_statx, test_fd, "", AT_EMPTY_PATH, STATX_BTIME,
			    &stx));
	ASSERT_RES((stx.stx_mask & STATX_BTIME) != 0, _ret);
	ASSERT_RES(stx.stx_btime.tv_sec != 0 || stx.stx_btime.tv_nsec != 0,
		   _ret);
	// Verify that the birth time is within the time window around file creation
	ASSERT_RES(stx.stx_btime.tv_sec >= before_create.tv_sec - 1, _ret);
	ASSERT_RES(stx.stx_btime.tv_sec <= after_create.tv_sec + 1, _ret);

	ASSERT_SUCC(close(test_fd));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(RAMFS_TEST_FILE));
	ASSERT_SUCC(unlink(EXFAT_TEST_FILE));
	ASSERT_SUCC(unlink(EXFAT_TEST_FILE_NOT_REQ));
	ASSERT_SUCC(umount(RAMFS_MOUNT_POINT));
	ASSERT_SUCC(umount_block_device(EXFAT_MOUNT_POINT));
	ASSERT_SUCC(close_block_device(blk_fd));

	ASSERT_SUCC(rmdir(EXFAT_MOUNT_POINT));
	ASSERT_SUCC(rmdir(RAMFS_MOUNT_POINT));
}
