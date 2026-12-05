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

static int prepare_removed_target(void)
{
	const char *dir = "/tmp/repro_dentry_dup";

	rmdir(dir);
	if (mkdir(dir, 0755) < 0) {
		perror("mkdir 1");
		return 1;
	}
	if (chdir(dir) < 0) {
		perror("chdir");
		return 1;
	}
	if (rmdir(dir) < 0) {
		perror("rmdir");
		return 1;
	}
	if (mkdir(dir, 0755) < 0) {
		perror("mkdir 2");
		return 1;
	}

	int fd = open("/tmp/repro_dentry_dup/a", O_CREAT | O_RDWR, 0644);
	if (fd < 0) {
		perror("open a");
		return 1;
	}
	close(fd);

	return 0;
}

FN_TEST(rename_into_removed_target_dir)
{
	struct stat st;
	int cwd = CHECK(open(".", O_RDONLY | O_DIRECTORY));

	CHECK_WITH(prepare_removed_target(), _ret == 0);
	TEST(rename("/tmp/repro_dentry_dup/a", "b"), ENOENT, _ret == -1);
	TEST_RES(lstat("/tmp/repro_dentry_dup/a", &st),
		 _ret == 0 && S_ISREG(st.st_mode));
	TEST_ERRNO(lstat("b", &st), ENOENT);

	CHECK(fchdir(cwd));
	CHECK(close(cwd));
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
	struct stat source, old_target, observed;

	CHECK(mkdir(OVERWRITE_DIR, 0700));
	CHECK(mkdir(SOURCE_DIR, 0700));
	CHECK(mkdir(TARGET_DIR, 0700));
	int old_fd = CHECK(open(TARGET_DIR, O_RDONLY | O_DIRECTORY));
	CHECK(stat(SOURCE_DIR, &source));
	CHECK(fstat(old_fd, &old_target));

	TEST_SUCC(rename(SOURCE_DIR, TARGET_DIR));
	TEST_ERRNO(lstat(SOURCE_DIR, &observed), ENOENT);
	TEST_RES(stat(TARGET_DIR, &observed),
		 _ret == 0 && observed.st_dev == source.st_dev &&
			 observed.st_ino == source.st_ino);
	TEST_RES(fstat(old_fd, &observed),
		 _ret == 0 && observed.st_dev == old_target.st_dev &&
			 observed.st_ino == old_target.st_ino);

	int fd = CHECK(open(INCOMING, O_CREAT | O_EXCL | O_WRONLY, 0600));
	CHECK(close(fd));
	TEST_SUCC(rename(INCOMING, MOVED_FILE));
	TEST_RES(stat(MOVED_FILE, &observed),
		 _ret == 0 && S_ISREG(observed.st_mode));

	TEST_SUCC(close(old_fd));
	TEST_SUCC(unlink(MOVED_FILE));
	TEST_SUCC(rmdir(TARGET_DIR));
	TEST_SUCC(rmdir(OVERWRITE_DIR));
}
END_TEST()
