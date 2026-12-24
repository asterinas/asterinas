// SPDX-License-Identifier: MPL-2.0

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
