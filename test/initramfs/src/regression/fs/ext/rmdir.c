// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define NON_EMPTY_DIR EXT_TEST_ROOT "/test_non_empty_dir"
#define NON_EMPTY_CHILD EXT_TEST_ROOT "/test_non_empty_dir/test.txt"

FN_TEST(rmdir_failed_non_empty_dir)
{
	ASSERT_SUCC(mkdir(NON_EMPTY_DIR, 0777));
	int fd = ASSERT_SUCC(open(NON_EMPTY_CHILD, O_CREAT | O_WRONLY, 0666));
	ASSERT_SUCC(close(fd));

	ASSERT_ERRNO(rmdir(NON_EMPTY_DIR), ENOTEMPTY);

	ASSERT_SUCC(unlink(NON_EMPTY_CHILD));
	ASSERT_SUCC(rmdir(NON_EMPTY_DIR));
}

FN_TEST(unlink_failed_on_directory)
{
	ASSERT_SUCC(mkdir(NON_EMPTY_DIR, 0777));
	ASSERT_ERRNO(unlink(NON_EMPTY_DIR), EISDIR);

	ASSERT_SUCC(rmdir(NON_EMPTY_DIR));
}
