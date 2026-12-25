// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/shared_symlink_test"

FN_BEFORE_ALL(prepare_base_dir)
{
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
}

FN_TEST(symlink_short_roundtrip)
{
	const char *file = BASE_DIR "/short_file";
	const char *link = BASE_DIR "/short_link";
	const char *data = "hello symlink";

	int fd = ASSERT_SUCC(open(file, O_CREAT | O_WRONLY, 0644));
	ASSERT_RES(write(fd, data, strlen(data)),
		   _ret == (ssize_t)strlen(data));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(symlink(file, link));

	char buf[PATH_MAX];
	ASSERT_RES(readlink(link, buf, sizeof(buf)),
		   _ret == (ssize_t)strlen(file) &&
			   memcmp(buf, file, strlen(file)) == 0);

	// Open via symlink and verify content
	char rbuf[64];
	fd = ASSERT_SUCC(open(link, O_RDONLY));
	ASSERT_RES(read(fd, rbuf, sizeof(rbuf)),
		   _ret == (ssize_t)strlen(data) &&
			   memcmp(rbuf, data, strlen(data)) == 0);
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(unlink(link));
	ASSERT_SUCC(unlink(file));
}

FN_TEST(symlink_long_roundtrip)
{
	// Build a deeply nested path exceeding 60 chars to trigger slow symlink
	const char *dirs[] = {
		BASE_DIR "/aaaa",
		BASE_DIR "/aaaa/bbbb",
		BASE_DIR "/aaaa/bbbb/cccc",
		BASE_DIR "/aaaa/bbbb/cccc/dddd",
		BASE_DIR "/aaaa/bbbb/cccc/dddd/eeee",
		BASE_DIR "/aaaa/bbbb/cccc/dddd/eeee/ffff",
		BASE_DIR "/aaaa/bbbb/cccc/dddd/eeee/ffff/gggg",
	};
	const char *target = BASE_DIR
		"/aaaa/bbbb/cccc/dddd/eeee/ffff/gggg/target_file";
	const char *link = BASE_DIR "/long_link";

	for (int i = 0; i < (int)(sizeof(dirs) / sizeof(dirs[0])); i++)
		ASSERT_SUCC(mkdir(dirs[i], 0755));

	int fd = ASSERT_SUCC(open(target, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	// Verify the target path is indeed > 60 chars
	ASSERT(strlen(target) > 60);

	ASSERT_SUCC(symlink(target, link));

	char buf[PATH_MAX];
	ASSERT_RES(readlink(link, buf, sizeof(buf)),
		   _ret == (ssize_t)strlen(target) &&
			   memcmp(buf, target, strlen(target)) == 0);

	ASSERT_SUCC(unlink(link));
	ASSERT_SUCC(unlink(target));
	for (int i = (int)(sizeof(dirs) / sizeof(dirs[0])) - 1; i >= 0; i--)
		ASSERT_SUCC(rmdir(dirs[i]));
}

FN_TEST(symlink_too_long_enametoolong)
{
	const char *link = BASE_DIR "/toolong_link";

	// Build a target string that exceeds PATH_MAX (4096)
	char long_target[PATH_MAX + 2];
	memset(long_target, 'x', sizeof(long_target) - 1);
	long_target[sizeof(long_target) - 1] = '\0';

	ASSERT_ERRNO(symlink(long_target, link), ENAMETOOLONG);
}

FN_TEST(readlink_regular_file_einval)
{
	const char *file = BASE_DIR "/regular_file";

	int fd = ASSERT_SUCC(open(file, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	char buf[PATH_MAX];
	ASSERT_ERRNO(readlink(file, buf, sizeof(buf)), EINVAL);

	ASSERT_SUCC(unlink(file));
}

FN_TEST(dangling_symlink_enoent)
{
	const char *link = BASE_DIR "/dangling_link";
	const char *target = BASE_DIR "/nonexistent_target";

	ASSERT_SUCC(symlink(target, link));

	// Opening through a dangling symlink should fail with ENOENT
	ASSERT_ERRNO(open(link, O_RDONLY), ENOENT);

	// The symlink itself should still exist
	struct stat st;
	ASSERT_SUCC(lstat(link, &st));

	ASSERT_SUCC(unlink(link));
}

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
