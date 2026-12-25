// SPDX-License-Identifier: MPL-2.0

#include <ctype.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../../common/test.h"

#define DEVICE "/dev/vdb"
#define FILE_NAME "name_hash.txt"
#define TEST_FILE "/exfat/" FILE_NAME

#define SCAN_SIZE (16 << 20)
#define ENTRY_SIZE 32
#define ENTRY_STREAM 0xC0
#define ENTRY_NAME 0xC1

static uint8_t *disk;

// Computes the hash of the up-cased UTF-16LE name, as the exFAT specification defines it.
static uint16_t expected_hash(void)
{
	uint16_t hash = 0;

	for (const char *c = FILE_NAME; *c != '\0'; c++) {
		hash = (uint16_t)((hash << 15) | (hash >> 1)) + toupper(*c);
		hash = (uint16_t)((hash << 15) | (hash >> 1));
	}

	return hash;
}

// Returns the name hash stored on the disk, or -1 if the file is not found.
static int stored_hash(void)
{
	uint8_t name[ENTRY_SIZE] = { ENTRY_NAME };

	for (size_t i = 0; i < strlen(FILE_NAME); i++)
		name[2 + 2 * i] = FILE_NAME[i];

	for (size_t i = ENTRY_SIZE; i < SCAN_SIZE; i += ENTRY_SIZE) {
		uint8_t *stream = disk + i - ENTRY_SIZE;
		if (stream[0] == ENTRY_STREAM &&
		    memcmp(disk + i, name, ENTRY_SIZE) == 0)
			return stream[4] | stream[5] << 8;
	}

	return -1;
}

FN_SETUP(create_file)
{
	int fd = CHECK(open(TEST_FILE, O_CREAT | O_WRONLY, 0644));
	CHECK(close(fd));
	sync();

	disk = CHECK_WITH(malloc(SCAN_SIZE), _ret != NULL);
	fd = CHECK(open(DEVICE, O_RDONLY));
	for (size_t done = 0; done < SCAN_SIZE;)
		done += CHECK_WITH(read(fd, disk + done, SCAN_SIZE - done),
				   _ret > 0);
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(name_hash_uses_up_cased_name)
{
	TEST_RES(stored_hash(), _ret == expected_hash());
}
END_TEST()

FN_SETUP(cleanup)
{
	free(disk);
	CHECK(unlink(TEST_FILE));
}
END_SETUP()
