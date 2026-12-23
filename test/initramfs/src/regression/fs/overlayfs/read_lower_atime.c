// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_read_lower_atime"

#include "ovl_common.h"

#define LOWER_FILE "lower_file"
#define UPPER_FILE "upper_file"
#define OLD_ATIME 946684800

static void set_atime(const char *path, time_t atime)
{
	struct timespec times[2] = {
		{ .tv_sec = atime },
		{ .tv_nsec = UTIME_OMIT },
	};
	CHECK(utimensat(AT_FDCWD, path, times, 0));
}

static void read_one_byte(const char *path)
{
	char buf[1];
	int fd = CHECK(open(path, O_RDONLY));
	CHECK_WITH(read(fd, buf, sizeof(buf)), _ret == 1);
	CHECK(close(fd));
}

FN_SETUP(init)
{
	create_overlay_dirs();
	write_file(LOWER_DIR "/" LOWER_FILE, "hello");
	set_atime(LOWER_DIR "/" LOWER_FILE, OLD_ATIME);
	mount_overlay();
}
END_SETUP()

FN_TEST(read_lower_skips_copyup_and_atime)
{
	struct stat st;

	read_one_byte(MERGED_DIR "/" LOWER_FILE);
	TEST_ERRNO(lstat(UPPER_DIR "/" LOWER_FILE, &st), ENOENT);
	TEST_RES(stat(LOWER_DIR "/" LOWER_FILE, &st), st.st_atime == OLD_ATIME);

	write_file(MERGED_DIR "/" UPPER_FILE, "world");
	set_atime(MERGED_DIR "/" UPPER_FILE, OLD_ATIME);
	read_one_byte(MERGED_DIR "/" UPPER_FILE);
	TEST_RES(stat(UPPER_DIR "/" UPPER_FILE, &st), st.st_atime != OLD_ATIME);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(umount(MERGED_DIR));
	CHECK_WITH(unlink(UPPER_DIR "/" UPPER_FILE),
		   _ret == 0 || errno == ENOENT);
	CHECK_WITH(unlink(UPPER_DIR "/" LOWER_FILE),
		   _ret == 0 || errno == ENOENT);
	CHECK(unlink(LOWER_DIR "/" LOWER_FILE));
	remove_overlay_dirs();
	CHECK(rmdir(LOWER_DIR));
	CHECK(rmdir(BASE_DIR));
}
END_SETUP()
