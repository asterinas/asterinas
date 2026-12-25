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
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/namei_test"

#define DIR_A BASE_DIR "/a"
#define DIR_B BASE_DIR "/b"

FN_BEFORE_ALL(prepare_base_dir)
{
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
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

	ASSERT_SUCC(mkdir(DIR_A, 0755));
	ASSERT_SUCC(mkdir(DIR_B, 0755));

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

	ASSERT_SUCC(mkdir(DIR_A, 0755));
	ASSERT_SUCC(mkdir(DIR_B, 0755));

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
		   _ret == sizeof(src_data) &&
			   memcmp(buf, src_data, sizeof(src_data)) == 0);
	ASSERT_SUCC(close(fd));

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

	ASSERT_SUCC(mkdir(parent, 0755));
	ASSERT_SUCC(mkdir(child, 0755));
	ASSERT_SUCC(mkdir(new_parent, 0755));

	struct stat st_new_parent;
	ASSERT_SUCC(stat(new_parent, &st_new_parent));

	ASSERT_SUCC(rename(child, new_child));

	struct stat st_dotdot;
	const char *dotdot_path = BASE_DIR "/new_parent/child/..";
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
	ASSERT_SUCC(mkdir(OPEN_DIR_TEST_DIR, 0755));
	ASSERT_SUCC(mkdir(OPEN_DIR_TARGET, 0755));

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

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
