// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/exfat/utimensat"

FN_SETUP(init)
{
	int fd = CHECK(creat(TEST_FILE, 0644));
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(out_of_range_times_are_clamped)
{
	struct timespec times[2] = { { .tv_nsec = UTIME_OMIT },
				     { .tv_sec = 10 } };
	struct stat st;

	TEST_SUCC(utimensat(AT_FDCWD, TEST_FILE, times, 0));
	TEST_RES(stat(TEST_FILE, &st), st.st_mtime == 315532800);

	times[1].tv_sec = 8000000000;
	TEST_SUCC(utimensat(AT_FDCWD, TEST_FILE, times, 0));
	TEST_RES(stat(TEST_FILE, &st), st.st_mtime == 4354819199);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(TEST_FILE));
}
END_SETUP()
