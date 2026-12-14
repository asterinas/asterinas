// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define DIRECTORY EXT_TEST_ROOT "/remount"
#define FILE_PATH DIRECTORY "/data"
#define BLOCK_SIZE 4096
#define EXTENTS 400
#define KEPT_EXTENTS 371
#define FINAL_BLOCKS (EXTENTS * 3 + 2)

static const char *phase;

FN_BEFORE_ALL(read_phase)
{
	phase = getenv("EXT_REMOUNT_PHASE");
	ASSERT_RES(phase, _ret != NULL);
	ASSERT_RES(strcmp(phase, "prepare") == 0 ||
			   strcmp(phase, "verify") == 0,
		   _ret);
}

/* The shell runs these phases on opposite sides of a real device remount. */
FN_TEST(sparse_split_truncate_and_remount)
{
	char buffer[BLOCK_SIZE];
	if (!strcmp(phase, "prepare")) {
		ASSERT_SUCC(mkdir(DIRECTORY, 0755));
		int fd = ASSERT_SUCC(
			open(DIRECTORY "/original", O_CREAT | O_RDWR, 0644));
		for (int i = 0; i < EXTENTS; i++) {
			memset(buffer, i % 251 + 1, sizeof(buffer));
			ASSERT_RES(pwrite(fd, buffer, sizeof(buffer),
					  (off_t)i * 3 * BLOCK_SIZE),
				   _ret == sizeof(buffer));
		}
		ASSERT_SUCC(ftruncate(fd, (KEPT_EXTENTS * 3 - 2) * BLOCK_SIZE));
		ASSERT_SUCC(ftruncate(fd, FINAL_BLOCKS * BLOCK_SIZE));
		ASSERT_SUCC(fsync(fd));
		ASSERT_SUCC(close(fd));
		ASSERT_SUCC(rename(DIRECTORY "/original", FILE_PATH));
		fd = ASSERT_SUCC(
			open(DIRECTORY "/unlinked", O_CREAT | O_RDWR, 0644));
		ASSERT_SUCC(unlink(DIRECTORY "/unlinked"));
		ASSERT_RES(write(fd, "alive", 5), _ret == 5);
		ASSERT_RES(pread(fd, buffer, 5, 0),
			   _ret == 5 && memcmp(buffer, "alive", 5) == 0);
		ASSERT_SUCC(close(fd));
	} else {
		int fd = ASSERT_SUCC(open(FILE_PATH, O_RDONLY));
		struct stat st;
		ASSERT_RES(fstat(fd, &st),
			   st.st_size == FINAL_BLOCKS * BLOCK_SIZE);
		for (int block = 0; block < FINAL_BLOCKS; block++) {
			memset(buffer, 0xff, sizeof(buffer));
			unsigned char expected =
				block % 3 == 0 && block / 3 < KEPT_EXTENTS ?
					block / 3 % 251 + 1 :
					0;
			ASSERT_RES(pread(fd, buffer, sizeof(buffer),
					 (off_t)block * BLOCK_SIZE),
				   _ret == sizeof(buffer) &&
					   buffer_is_filled(buffer,
							    sizeof(buffer),
							    expected));
		}
		ASSERT_SUCC(close(fd));
		ASSERT_SUCC(unlink(FILE_PATH));
		ASSERT_SUCC(rmdir(DIRECTORY));
	}
}
