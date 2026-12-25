// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../../common/test.h"

#define DEVICE "/dev/vdb"
#define NEW_NAME "empty_new.txt"
#define CUT_NAME "empty_cut.txt"

#define SCAN_SIZE (16 << 20)
#define ENTRY_SIZE 32
#define ENTRY_STREAM 0xC0
#define ENTRY_NAME 0xC1
#define NO_FAT_CHAIN 0x02

static uint8_t *disk;

// Returns the stream entry of a file on the disk, or NULL if it is not found.
static uint8_t *find_stream(const char *file_name)
{
	uint8_t name[ENTRY_SIZE] = { ENTRY_NAME };

	for (size_t i = 0; i < strlen(file_name); i++)
		name[2 + 2 * i] = file_name[i];

	for (size_t i = ENTRY_SIZE; i < SCAN_SIZE; i += ENTRY_SIZE) {
		uint8_t *stream = disk + i - ENTRY_SIZE;
		if (stream[0] == ENTRY_STREAM &&
		    memcmp(disk + i, name, ENTRY_SIZE) == 0)
			return stream;
	}

	return NULL;
}

static int is_empty_stream(const char *file_name)
{
	static const uint8_t zeros[12];
	uint8_t *stream = find_stream(file_name);

	// Bytes 20 to 31 hold the first cluster and the data length.
	return stream != NULL && (stream[1] & NO_FAT_CHAIN) == 0 &&
	       memcmp(stream + 20, zeros, sizeof(zeros)) == 0;
}

FN_SETUP(create_files)
{
	static char data[20000];

	int fd = CHECK(open("/exfat/" NEW_NAME, O_CREAT | O_WRONLY, 0644));
	CHECK(close(fd));

	fd = CHECK(open("/exfat/" CUT_NAME, O_CREAT | O_WRONLY, 0644));
	CHECK_WITH(write(fd, data, sizeof(data)), _ret == sizeof(data));
	CHECK(fsync(fd));
	CHECK(ftruncate(fd, 0));
	CHECK(fsync(fd));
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

FN_TEST(new_file_has_no_chain)
{
	TEST_RES(is_empty_stream(NEW_NAME), _ret == 1);
}
END_TEST()

FN_TEST(truncated_file_has_no_chain)
{
	TEST_RES(is_empty_stream(CUT_NAME), _ret == 1);
}
END_TEST()

FN_SETUP(cleanup)
{
	free(disk);
	CHECK(unlink("/exfat/" NEW_NAME));
	CHECK(unlink("/exfat/" CUT_NAME));
}
END_SETUP()
