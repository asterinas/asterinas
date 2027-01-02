// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define FILE_NAME "/exfat/unlink_reclaim"
#define FILE_NAME2 "/exfat/unlink_reclaim2"
#define DATA "still readable"

/* The test volume is 512 MiB, so two of these files do not fit. */
#define FILE_SIZE (300UL << 20)

FN_SETUP(remove_files)
{
	CHECK_WITH(unlink(FILE_NAME), _ret == 0 || errno == ENOENT);
	CHECK_WITH(unlink(FILE_NAME2), _ret == 0 || errno == ENOENT);
}
END_SETUP()

FN_TEST(unlink_frees_space)
{
	for (int i = 0; i < 3; i++) {
		int fd = TEST_SUCC(open(FILE_NAME, O_CREAT | O_RDWR, 0644));
		TEST_SUCC(ftruncate(fd, FILE_SIZE));
		TEST_SUCC(close(fd));
		TEST_SUCC(unlink(FILE_NAME));
	}
}
END_TEST()

FN_TEST(rename_over_file_frees_space)
{
	for (int i = 0; i < 3; i++) {
		int fd = TEST_SUCC(open(FILE_NAME, O_CREAT | O_RDWR, 0644));
		TEST_SUCC(ftruncate(fd, FILE_SIZE));
		TEST_SUCC(close(fd));

		fd = TEST_SUCC(open(FILE_NAME2, O_CREAT | O_RDWR, 0644));
		TEST_SUCC(close(fd));
		TEST_SUCC(rename(FILE_NAME2, FILE_NAME));
	}
	TEST_SUCC(unlink(FILE_NAME));
}
END_TEST()

FN_TEST(unlinked_file_keeps_space_until_closed)
{
	char buf[sizeof(DATA)] = { 0 };

	int fd = TEST_SUCC(open(FILE_NAME, O_CREAT | O_RDWR, 0644));
	TEST_RES(write(fd, DATA, sizeof(DATA)), _ret == sizeof(DATA));
	TEST_SUCC(ftruncate(fd, FILE_SIZE));
	TEST_SUCC(unlink(FILE_NAME));

	int fd2 = TEST_SUCC(open(FILE_NAME2, O_CREAT | O_RDWR, 0644));
	TEST_ERRNO(ftruncate(fd2, FILE_SIZE), ENOSPC);
	TEST_RES(pread(fd, buf, sizeof(buf), 0),
		 _ret == sizeof(DATA) && strcmp(buf, DATA) == 0);

	TEST_SUCC(close(fd));
	TEST_SUCC(ftruncate(fd2, FILE_SIZE));
	TEST_SUCC(close(fd2));
	TEST_SUCC(unlink(FILE_NAME2));
}
END_TEST()
