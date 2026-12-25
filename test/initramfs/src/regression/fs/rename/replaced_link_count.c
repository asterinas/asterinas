// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

static char base[PATH_MAX];

static void make_path(char *buffer, const char *name)
{
	ASSERT_RES(snprintf(buffer, PATH_MAX, "%s/%s", base, name),
		   _ret > 0 && _ret < PATH_MAX);
}

static void cleanup_test_files(void)
{
	static const char *const files[] = { "old_file", "new_file",
					     "sub/old_file" };
	static const char *const dirs[] = { "old_dir", "new_dir", "sub/old_dir",
					    "sub" };
	char path[PATH_MAX];

	for (size_t i = 0; i < sizeof(files) / sizeof(files[0]); i++) {
		make_path(path, files[i]);
		ASSERT_RES(unlink(path), _ret == 0 || errno == ENOENT);
	}
	for (size_t i = 0; i < sizeof(dirs) / sizeof(dirs[0]); i++) {
		make_path(path, dirs[i]);
		ASSERT_RES(rmdir(path), _ret == 0 || errno == ENOENT);
	}
	ASSERT_RES(rmdir(base), _ret == 0 || errno == ENOENT);
}

FN_BEFORE_ALL(create_base_dir)
{
	const char *dir = getenv("TEST_TMPDIR");
	char path[PATH_MAX];

	if (!dir) {
		dir = "/tmp";
	}
	ASSERT_RES(snprintf(base, sizeof(base), "%s/rename_replaced", dir),
		   _ret > 0 && (size_t)_ret < sizeof(base));
	cleanup_test_files();

	ASSERT_SUCC(mkdir(base, 0755));
	make_path(path, "sub");
	ASSERT_SUCC(mkdir(path, 0755));
}

FN_TEST(replace_file)
{
	char old_path[PATH_MAX];
	char other_dir_path[PATH_MAX];
	char new_path[PATH_MAX];
	struct stat st;
	int fd;

	make_path(old_path, "old_file");
	make_path(other_dir_path, "sub/old_file");
	make_path(new_path, "new_file");
	fd = ASSERT_SUCC(open(old_path, O_CREAT | O_EXCL | O_WRONLY, 0600));
	ASSERT_SUCC(close(fd));
	fd = ASSERT_SUCC(
		open(other_dir_path, O_CREAT | O_EXCL | O_WRONLY, 0600));
	ASSERT_SUCC(close(fd));

	// Replace a file with one from the same directory.
	fd = ASSERT_SUCC(open(new_path, O_CREAT | O_EXCL | O_RDWR, 0600));
	ASSERT_SUCC(rename(old_path, new_path));
	ASSERT_RES(fstat(fd, &st), st.st_nlink == 0);
	ASSERT_SUCC(close(fd));

	// Replace a file with one from another directory.
	fd = ASSERT_SUCC(open(new_path, O_RDWR));
	ASSERT_SUCC(rename(other_dir_path, new_path));
	ASSERT_RES(fstat(fd, &st), st.st_nlink == 0);
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(unlink(new_path));
}

FN_TEST(replace_dir)
{
	char old_path[PATH_MAX];
	char other_dir_path[PATH_MAX];
	char new_path[PATH_MAX];
	char parent_path[PATH_MAX];
	struct stat st;
	int fd;

	make_path(old_path, "old_dir");
	make_path(other_dir_path, "sub/old_dir");
	make_path(new_path, "new_dir");
	make_path(parent_path, "sub");
	ASSERT_SUCC(mkdir(old_path, 0755));
	ASSERT_SUCC(mkdir(other_dir_path, 0755));
	ASSERT_SUCC(mkdir(new_path, 0755));

	// Replace a directory with one from the same directory.
	fd = ASSERT_SUCC(open(new_path, O_RDONLY | O_DIRECTORY));
	ASSERT_SUCC(rename(old_path, new_path));
	ASSERT_RES(fstat(fd, &st), st.st_nlink == 0);
	ASSERT_SUCC(close(fd));

	// Replace a directory with one from another directory.
	fd = ASSERT_SUCC(open(new_path, O_RDONLY | O_DIRECTORY));
	ASSERT_SUCC(rename(other_dir_path, new_path));
	ASSERT_RES(fstat(fd, &st), st.st_nlink == 0);
	ASSERT_SUCC(close(fd));

	// The parent of the source is not empty, so it cannot be replaced.
	ASSERT_SUCC(mkdir(other_dir_path, 0755));
	ASSERT_ERRNO(rename(other_dir_path, parent_path), ENOTEMPTY);
	ASSERT_SUCC(rmdir(other_dir_path));

	ASSERT_SUCC(rmdir(new_path));
}

FN_AFTER_ALL(cleanup)
{
	cleanup_test_files();
}
