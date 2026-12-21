// SPDX-License-Identifier: MPL-2.0
// Reproducer for Asterinas v0.19.0:
//   panic: internal error: entered unreachable code: two distinct DirDentry's
//   with identical DentryKey at vfs/path/dentry.rs

#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

static void prepare_removed_target(void)
{
	const char *dir = "/tmp/repro_dentry_dup";

	CHECK(mkdir(dir, 0755));
	CHECK(chdir(dir));
	CHECK(rmdir(dir));
	CHECK(mkdir(dir, 0755));

	int fd = CHECK(open("/tmp/repro_dentry_dup/a", O_CREAT | O_RDWR, 0644));
	CHECK(close(fd));
}

FN_TEST(rename_into_removed_target_dir)
{
	struct stat st;
	int cwd = TEST_SUCC(open(".", O_RDONLY | O_DIRECTORY));

	prepare_removed_target();
	TEST(rename("/tmp/repro_dentry_dup/a", "b"), ENOENT, _ret == -1);
	TEST_RES(lstat("/tmp/repro_dentry_dup/a", &st),
		 _ret == 0 && S_ISREG(st.st_mode));
	TEST_ERRNO(lstat("b", &st), ENOENT);

	TEST_SUCC(fchdir(cwd));
	TEST_SUCC(close(cwd));
	TEST_SUCC(unlink("/tmp/repro_dentry_dup/a"));
	TEST_SUCC(rmdir("/tmp/repro_dentry_dup"));
}
END_TEST()

#define OVERWRITE_DIR "/tmp/rename-overwrite-dir"
#define SOURCE_DIR OVERWRITE_DIR "/a"
#define TARGET_DIR OVERWRITE_DIR "/b"
#define INCOMING OVERWRITE_DIR "/incoming"
#define MOVED_FILE TARGET_DIR "/incoming"

FN_TEST(rename_over_empty_directory_preserves_source)
{
	struct stat source = { 0 }, old_target = { 0 }, observed;

	TEST_SUCC(mkdir(OVERWRITE_DIR, 0700));
	TEST_SUCC(mkdir(SOURCE_DIR, 0700));
	TEST_SUCC(mkdir(TARGET_DIR, 0700));
	int old_fd = TEST_SUCC(open(TARGET_DIR, O_RDONLY | O_DIRECTORY));
	TEST_SUCC(stat(SOURCE_DIR, &source));
	TEST_SUCC(fstat(old_fd, &old_target));

	TEST_SUCC(rename(SOURCE_DIR, TARGET_DIR));
	TEST_ERRNO(lstat(SOURCE_DIR, &observed), ENOENT);
	TEST_RES(stat(TARGET_DIR, &observed),
		 _ret == 0 && observed.st_dev == source.st_dev &&
			 observed.st_ino == source.st_ino);
	TEST_RES(fstat(old_fd, &observed),
		 _ret == 0 && observed.st_dev == old_target.st_dev &&
			 observed.st_ino == old_target.st_ino);

	int fd = TEST_SUCC(open(INCOMING, O_CREAT | O_EXCL | O_WRONLY, 0600));
	TEST_SUCC(close(fd));
	TEST_SUCC(rename(INCOMING, MOVED_FILE));
	TEST_RES(stat(MOVED_FILE, &observed),
		 _ret == 0 && S_ISREG(observed.st_mode));

	TEST_SUCC(close(old_fd));
	TEST_SUCC(unlink(MOVED_FILE));
	TEST_SUCC(rmdir(TARGET_DIR));
	TEST_SUCC(rmdir(OVERWRITE_DIR));
}
END_TEST()
