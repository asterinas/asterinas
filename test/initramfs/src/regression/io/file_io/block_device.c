// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/test.h"
#include "../../common/by_subsystem/block.h"
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define SECTOR_SIZE 512

// Verifies that seeking to the end of a block device reports the same
// byte-granular size that the block-device ioctl reports.
FN_TEST(seek_end_matches_block_device_size)
{
	int fd;
	uint64_t block_device_size;

	fd = ASSERT_SUCC(open_block_device(BLOCK_VDB_EXFAT));

	ASSERT_SUCC(ioctl(fd, BLKGETSIZE64, &block_device_size));
	ASSERT_RES(lseek(fd, 0, SEEK_END), (uint64_t)_ret == block_device_size);
	ASSERT_RES(lseek(fd, -SECTOR_SIZE, SEEK_END),
		   (uint64_t)_ret == block_device_size - SECTOR_SIZE);

	ASSERT_SUCC(close_block_device(fd));
}

// Verifies that short and non-sector-aligned block-device reads return the
// requested byte range instead of leaking sector-sized read internals.
FN_TEST(short_unaligned_pread_matches_sector_bytes)
{
	int fd;
	uint8_t reference[SECTOR_SIZE * 2];
	uint8_t short_read[64];
	struct small_read {
		uint8_t bytes[13];
	} small_read;

	fd = ASSERT_SUCC(open_block_device(BLOCK_VDB_EXFAT));

	ASSERT_RES(pread(fd, reference, sizeof(reference), 0),
		   _ret == sizeof(reference));
	ASSERT_RES(pread(fd, short_read, sizeof(short_read), 0),
		   _ret == sizeof(short_read));
	ASSERT(memcmp(reference, short_read, sizeof(short_read)) == 0);
	ASSERT_RES(pread(fd, &small_read, sizeof(small_read), SECTOR_SIZE - 5),
		   _ret == sizeof(small_read));
	ASSERT(memcmp(reference + SECTOR_SIZE - 5, &small_read,
		      sizeof(small_read)) == 0);

	ASSERT_SUCC(close_block_device(fd));
}

// Verifies that unaligned block-device writes do not corrupt bytes outside the
// requested write range, including bytes from the neighboring sector.
FN_TEST(unaligned_pwrite_preserves_sector_bytes)
{
	int fd;
	uint8_t original[SECTOR_SIZE * 2];
	uint8_t after[SECTOR_SIZE * 2] = { 0 };
	uint8_t patch[] = { 'X', 'Y', 'Z' };

	fd = ASSERT_SUCC(open_block_device(BLOCK_VDB_EXFAT));

	ASSERT_RES(pread(fd, original, sizeof(original), 0),
		   _ret == sizeof(original));
	// Write three bytes around the first sector boundary. A buggy
	// read-modify-write path may accidentally change adjacent bytes.
	ssize_t written = pwrite(fd, patch, sizeof(patch), SECTOR_SIZE - 1);
	ssize_t bytes_read = pread(fd, after, sizeof(after), 0);
	int prefix = memcmp(original, after, SECTOR_SIZE - 1);
	int patched = memcmp(after + SECTOR_SIZE - 1, patch, sizeof(patch));
	int suffix = memcmp(original + SECTOR_SIZE + 2, after + SECTOR_SIZE + 2,
			    sizeof(original) - SECTOR_SIZE - 2);

	// Restore the shared exFAT boot sector before any check can abort.
	ASSERT_RES(pwrite(fd, original, sizeof(original), 0),
		   _ret == sizeof(original));

	ASSERT(written == sizeof(patch));
	ASSERT(bytes_read == sizeof(after));
	ASSERT(prefix == 0);
	ASSERT(patched == 0);
	ASSERT(suffix == 0);
	ASSERT_SUCC(close_block_device(fd));
}
