// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "../../common/test.h"

#define BASE_DIR "/ext2/namei_test"

#define DIR_A BASE_DIR "/a"
#define DIR_B BASE_DIR "/b"

static void ensure_dir(const char *path)
{
	ASSERT_RES(mkdir(path, 0755), _ret >= 0 || errno == EEXIST);
}

static void remove_file_if_exists(const char *path)
{
	if (unlink(path) == -1 && errno != ENOENT) {
		fprintf(stderr, "cleanup failed: unlink(%s): %s\n", path,
			strerror(errno));
		exit(EXIT_FAILURE);
	}
}

static void remove_dir_if_exists(const char *path)
{
	if (rmdir(path) == -1 && errno != ENOENT) {
		fprintf(stderr, "cleanup failed: rmdir(%s): %s\n", path,
			strerror(errno));
		exit(EXIT_FAILURE);
	}
}

FN_BEFORE_ALL(prepare_base_dir)
{
	ensure_dir(BASE_DIR);
}

/* creat(".") should fail with EISDIR */
FN_TEST(create_dot_eisdir)
{
	ASSERT_ERRNO(creat(BASE_DIR "/.", 0644), EISDIR);
}

/* rename a file across directories */
FN_TEST(rename_cross_dir)
{
	const char *old_path = DIR_A "/move_me";
	const char *new_path = DIR_B "/move_me";

	remove_file_if_exists(new_path);
	remove_file_if_exists(old_path);
	remove_dir_if_exists(DIR_B);
	remove_dir_if_exists(DIR_A);

	ensure_dir(DIR_A);
	ensure_dir(DIR_B);

	int fd = ASSERT_SUCC(creat(old_path, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(rename(old_path, new_path));

	ASSERT_ERRNO(access(old_path, F_OK), ENOENT);
	ASSERT_SUCC(access(new_path, F_OK));

	ASSERT_SUCC(unlink(new_path));
	ASSERT_SUCC(rmdir(DIR_B));
	ASSERT_SUCC(rmdir(DIR_A));
}

/* rename replaces an existing file in another directory */
FN_TEST(rename_cross_dir_replace)
{
	const char *src = DIR_A "/replace_file";
	const char *dst = DIR_B "/replace_file";

	remove_file_if_exists(dst);
	remove_file_if_exists(src);
	remove_dir_if_exists(DIR_B);
	remove_dir_if_exists(DIR_A);

	ensure_dir(DIR_A);
	ensure_dir(DIR_B);

	const char src_data[] = "source_data";
	int fd = ASSERT_SUCC(open(src, O_CREAT | O_WRONLY, 0644));
	ASSERT_RES(write(fd, src_data, sizeof(src_data)),
		   _ret == (ssize_t)sizeof(src_data));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(creat(dst, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(rename(src, dst));

	ASSERT_ERRNO(access(src, F_OK), ENOENT);

	char buf[64] = { 0 };
	fd = ASSERT_SUCC(open(dst, O_RDONLY));
	ASSERT_RES(read(fd, buf, sizeof(buf)),
		   _ret == (ssize_t)sizeof(src_data));
	ASSERT_SUCC(close(fd));

	ASSERT_RES(strcmp(buf, src_data), _ret == 0);

	ASSERT_SUCC(unlink(dst));
	ASSERT_SUCC(rmdir(DIR_B));
	ASSERT_SUCC(rmdir(DIR_A));
}

/* rename a directory updates ".." to point to the new parent */
FN_TEST(rename_dir_dotdot)
{
	const char *parent = BASE_DIR "/old_parent";
	const char *child = BASE_DIR "/old_parent/child";
	const char *new_parent = BASE_DIR "/new_parent";
	const char *new_child = BASE_DIR "/new_parent/child";

	remove_dir_if_exists(new_child);
	remove_dir_if_exists(new_parent);
	remove_dir_if_exists(child);
	remove_dir_if_exists(parent);

	ensure_dir(parent);
	ensure_dir(child);
	ensure_dir(new_parent);

	struct stat st_new_parent;
	ASSERT_SUCC(stat(new_parent, &st_new_parent));

	ASSERT_SUCC(rename(child, new_child));

	struct stat st_dotdot;
	const char *dotdot_path = BASE_DIR "/new_parent/child/..";
	ASSERT_SUCC(stat(dotdot_path, &st_dotdot));

	ASSERT_RES(stat(dotdot_path, &st_dotdot),
		   st_dotdot.st_ino == st_new_parent.st_ino);

	ASSERT_SUCC(rmdir(new_child));
	ASSERT_SUCC(rmdir(new_parent));
	ASSERT_SUCC(rmdir(parent));
}

/* open + O_CREAT + O_DIRECTORY on existing directory edge cases */

#define OPEN_DIR_TEST_DIR BASE_DIR "/open_dir_test"
#define OPEN_DIR_TARGET OPEN_DIR_TEST_DIR "/objd"

FN_TEST(open_dir_errors)
{
	ensure_dir(OPEN_DIR_TEST_DIR);
	ensure_dir(OPEN_DIR_TARGET);

	// `O_CREAT | O_DIRECTORY` -> `EINVAL`.
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_CREAT | O_DIRECTORY | O_RDONLY,
			  0644),
		     EINVAL);
	ASSERT_ERRNO(open(OPEN_DIR_TARGET,
			  O_CREAT | O_EXCL | O_DIRECTORY | O_WRONLY, 0644),
		     EINVAL);
	ASSERT_ERRNO(open(OPEN_DIR_TARGET,
			  O_CREAT | O_EXCL | O_DIRECTORY | O_RDWR, 0644),
		     EINVAL);

	// `O_CREAT` -> `EISDIR`.
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_CREAT | O_RDONLY, 0644), EISDIR);
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_CREAT | O_WRONLY, 0644), EISDIR);
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_CREAT | O_RDWR, 0644), EISDIR);

	// `O_CREAT | O_EXCL` -> `EEXIST`.
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_CREAT | O_EXCL | O_RDONLY, 0644),
		     EEXIST);
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_CREAT | O_EXCL | O_WRONLY, 0644),
		     EEXIST);
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_CREAT | O_EXCL | O_RDWR, 0644),
		     EEXIST);

	// None above -> `EISDIR`.
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_WRONLY), EISDIR);
	ASSERT_ERRNO(open(OPEN_DIR_TARGET, O_RDWR), EISDIR);

	ASSERT_SUCC(rmdir(OPEN_DIR_TARGET));
	ASSERT_SUCC(rmdir(OPEN_DIR_TEST_DIR));
}
