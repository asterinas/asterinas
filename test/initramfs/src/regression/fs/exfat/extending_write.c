// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/exfat/extending_write"
#define BLOCK_SIZE 4096

#define NR_ROUNDS 100
#define NR_WRITERS 4
#define NR_BLOCKS 64

static char block[BLOCK_SIZE];

// Returns whether every byte of a block in the file has the given value.
static int block_is_filled_with(int fd, int index, char value)
{
	if (pread(fd, block, BLOCK_SIZE, index * BLOCK_SIZE) != BLOCK_SIZE)
		return 0;

	for (int i = 0; i < BLOCK_SIZE; i++)
		if (block[i] != value)
			return 0;

	return 1;
}

static void write_every_nth_block(int fd, int writer)
{
	memset(block, 'a' + writer, BLOCK_SIZE);
	for (int i = writer; i < NR_BLOCKS; i += NR_WRITERS)
		if (pwrite(fd, block, BLOCK_SIZE, i * BLOCK_SIZE) != BLOCK_SIZE)
			_exit(EXIT_FAILURE);
	_exit(EXIT_SUCCESS);
}

// Several processes extend one file at the same time, each writing its own blocks.
FN_TEST(parallel_extending_writes_keep_all_data)
{
	int nr_failed_writers = 0;
	int nr_wrong_sizes = 0;
	int nr_lost_blocks = 0;

	for (int round = 0; round < NR_ROUNDS; round++) {
		struct stat stat;
		int status;
		int fd = CHECK(
			open(TEST_FILE, O_CREAT | O_TRUNC | O_RDWR, 0644));

		for (int i = 0; i < NR_WRITERS; i++)
			if (CHECK(fork()) == 0)
				write_every_nth_block(fd, i);
		for (int i = 0; i < NR_WRITERS; i++) {
			CHECK(wait(&status));
			nr_failed_writers += status != 0;
		}

		CHECK(fstat(fd, &stat));
		nr_wrong_sizes += stat.st_size != NR_BLOCKS * BLOCK_SIZE;
		for (int i = 0; i < NR_BLOCKS; i++)
			nr_lost_blocks += !block_is_filled_with(
				fd, i, 'a' + i % NR_WRITERS);
		CHECK(close(fd));
	}

	TEST_RES(nr_failed_writers, _ret == 0);
	TEST_RES(nr_wrong_sizes, _ret == 0);
	TEST_RES(nr_lost_blocks, _ret == 0);
	TEST_SUCC(unlink(TEST_FILE));
}
END_TEST()

// Leaves old data in free clusters, then skips blocks when writing to a new file.
static int count_dirty_blocks_after_skip(int flags)
{
	static char data[BLOCK_SIZE] __attribute__((aligned(BLOCK_SIZE)));
	int nr_dirty_blocks = 0;

	memset(data, 'x', BLOCK_SIZE);
	int fd = CHECK(open(TEST_FILE ".old", O_CREAT | O_RDWR, 0644));
	for (int i = 0; i < NR_BLOCKS; i++)
		CHECK_WITH(pwrite(fd, data, BLOCK_SIZE, i * BLOCK_SIZE),
			   _ret == BLOCK_SIZE);
	CHECK(fsync(fd));
	CHECK(ftruncate(fd, 0));
	CHECK(close(fd));
	CHECK(unlink(TEST_FILE ".old"));

	fd = CHECK(open(TEST_FILE, O_CREAT | O_RDWR | flags, 0644));
	CHECK_WITH(pwrite(fd, data, BLOCK_SIZE, (NR_BLOCKS - 1) * BLOCK_SIZE),
		   _ret == BLOCK_SIZE);
	CHECK(close(fd));

	fd = CHECK(open(TEST_FILE, O_RDONLY));
	for (int i = 0; i < NR_BLOCKS - 1; i++)
		nr_dirty_blocks += !block_is_filled_with(fd, i, 0);
	CHECK_WITH(block_is_filled_with(fd, NR_BLOCKS - 1, 'x'), _ret == 1);
	CHECK(close(fd));
	CHECK(unlink(TEST_FILE));

	return nr_dirty_blocks;
}

FN_TEST(skipped_range_reads_as_zeros)
{
	TEST_RES(count_dirty_blocks_after_skip(0), _ret == 0);
	TEST_RES(count_dirty_blocks_after_skip(O_DIRECT), _ret == 0);
}
END_TEST()
