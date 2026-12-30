// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_DIR "/ext2/symlink_test"
#define DIRECTORY_TARGET TEST_DIR "/dir"
#define REGULAR_TARGET TEST_DIR "/file"
#define DIRECTORY_SYMLINK TEST_DIR "/dir_link"
#define REGULAR_SYMLINK TEST_DIR "/file_link"

FN_BEFORE_ALL(prepare)
{
	int fd = -1;

	ASSERT_SUCC(mkdir(TEST_DIR, 0755));
	ASSERT_SUCC(mkdir(DIRECTORY_TARGET, 0755));

	fd = ASSERT_SUCC(
		open(REGULAR_TARGET, O_CREAT | O_RDWR | O_TRUNC, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(symlink("dir", DIRECTORY_SYMLINK));
	ASSERT_SUCC(symlink("file", REGULAR_SYMLINK));
}

FN_TEST(symlink_trailing_slash_nofollow)
{
	// `dir_link` points to a directory, so the trailing slash forces directory
	// semantics and the symlink must still be resolved with `O_NOFOLLOW`.
	int fd =
		ASSERT_SUCC(open(DIRECTORY_SYMLINK "/", O_RDONLY | O_NOFOLLOW));
	ASSERT_SUCC(close(fd));
}

FN_TEST(symlink_trailing_slash_nofollow_non_directory_returns_enotdir)
{
	// `file_link` points to a regular file, so the trailing slash still forces
	// directory semantics but the post-resolution check must reject it.
	ASSERT_ERRNO(open(REGULAR_SYMLINK "/", O_RDONLY | O_NOFOLLOW), ENOTDIR);
}

FN_TEST(open_creat_excl_nofollow_symlink)
{
	// `O_CREAT | O_EXCL | O_NOFOLLOW` on an existing symlink should return
	// `EEXIST` before the symlink-specific `ELOOP`.
	ASSERT_ERRNO(open(DIRECTORY_SYMLINK,
			  O_CREAT | O_EXCL | O_NOFOLLOW | O_RDWR, 0644),
		     EEXIST);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(unlink(REGULAR_SYMLINK));
	ASSERT_SUCC(unlink(DIRECTORY_SYMLINK));
	ASSERT_SUCC(unlink(REGULAR_TARGET));
	ASSERT_SUCC(rmdir(DIRECTORY_TARGET));
	ASSERT_SUCC(rmdir(TEST_DIR));
}
