// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define UMASK_FILE_A "umask_high_bits_a.tmp"
#define UMASK_FILE_B "umask_high_bits_b.tmp"

FN_TEST(umask_high_bits_truncated)
{
	int fd;
	struct stat st;

	/* Establish a known mask first. */
	(void)umask(0022);

	/*
	 * Linux truncates the requested mask with `mask & S_IRWXUGO` in
	 * kernel/sys.c instead of rejecting bits above 0777, and returns the
	 * previous mask.
	 */
	TEST_RES(umask(0xFFFF), _ret == 0022);

	/* The stored mask must be the truncated 0777, not the raw 0xFFFF. */
	TEST_RES(umask(0), _ret == 0777);

	/* With mask 0 a newly created file keeps the requested 0666. */
	fd = open(UMASK_FILE_A, O_CREAT | O_RDWR | O_TRUNC, 0666);
	TEST_RES(fd, _ret >= 0);
	TEST_RES(fstat(fd, &st), _ret == 0);
	TEST_RES(st.st_mode & 0777, _ret == 0666);
	close(fd);

	/* A full mask must clear all permission bits of a new file. */
	TEST_RES(umask(0777), _ret == 0);
	fd = open(UMASK_FILE_B, O_CREAT | O_RDWR | O_TRUNC, 0666);
	TEST_RES(fd, _ret >= 0);
	TEST_RES(fstat(fd, &st), _ret == 0);
	TEST_RES(st.st_mode & 0777, _ret == 0);
	close(fd);

	/* Only high bits set: accepted and truncated to 0. */
	TEST_RES(umask(0x8000), _ret == 0777);
	TEST_RES(umask(0), _ret == 0);

	/* Restore a conventional mask and remove the temporary files. */
	(void)umask(0022);
	TEST_RES(unlink(UMASK_FILE_A), _ret == 0);
	TEST_RES(unlink(UMASK_FILE_B), _ret == 0);
}
END_TEST()
