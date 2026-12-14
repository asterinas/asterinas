// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <unistd.h>

#include "../../common/test.h"

#define FDATASYNC_FILE "test_fdatasync.txt"
#define FSYNC_FILE "test_fsync.txt"

FN_BEFORE_ALL(select_filesystem)
{
	ASSERT_RES(getenv("SYNC_TEST_ROOT"), _ret != NULL);
	ASSERT_SUCC(chdir(getenv("SYNC_TEST_ROOT")));
}

#define TEST_SYNC_FILE(path, sync_fn)                                        \
	do {                                                                 \
		const char data[] = "Hello, sync test!\n";                   \
		int fd = ASSERT_SUCC(                                        \
			open(path, O_RDWR | O_CREAT | O_EXCL, 0600));        \
		ASSERT_RES(write(fd, data, sizeof(data)),                    \
			   _ret == sizeof(data));                            \
		ASSERT_SUCC(sync_fn(fd));                                    \
		char buffer[sizeof(data)];                                   \
		ASSERT_RES(pread(fd, buffer, sizeof(buffer), 0),             \
			   _ret == sizeof(buffer) &&                         \
				   memcmp(buffer, data, sizeof(data)) == 0); \
		ASSERT_SUCC(close(fd));                                      \
		ASSERT_SUCC(unlink(path));                                   \
	} while (0)

FN_TEST(fdatasync_file)
{
	TEST_SYNC_FILE(FDATASYNC_FILE, fdatasync);
}

FN_TEST(fsync_file)
{
	TEST_SYNC_FILE(FSYNC_FILE, fsync);
}
