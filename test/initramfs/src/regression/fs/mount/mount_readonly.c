// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <sched.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#include "../../common/test.h"

#define SOURCE "/tmp/readonly_source"
#define ALIAS "/tmp/readonly_alias"
#define CONTENT "ORIGINAL"
#define XATTR_NAME "user.test"
#define XATTR_VALUE "old"

FN_BEFORE_ALL(mount_fixtures)
{
	ASSERT_SUCC(unshare(CLONE_NEWNS));
	ASSERT_SUCC(mount(NULL, "/", NULL, MS_PRIVATE | MS_REC, NULL));

	ASSERT_SUCC(mkdir(SOURCE, 0755));
	ASSERT_SUCC(mount("tmpfs", SOURCE, "tmpfs", 0, NULL));

	int fd = ASSERT_SUCC(open(SOURCE "/file", O_CREAT | O_RDWR, 0666));
	ASSERT_SUCC(fchmod(fd, 0666));
	ASSERT_RES(write(fd, CONTENT, sizeof(CONTENT) - 1),
		   _ret == sizeof(CONTENT) - 1);
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(setxattr(SOURCE "/file", XATTR_NAME, XATTR_VALUE,
			     sizeof(XATTR_VALUE) - 1, 0));

	ASSERT_SUCC(mkfifo(SOURCE "/fifo", 0666));
	ASSERT_SUCC(mknod(SOURCE "/null", S_IFCHR | 0666, makedev(1, 3)));

	ASSERT_SUCC(mkdir(ALIAS, 0755));
	ASSERT_SUCC(mount(SOURCE, ALIAS, NULL, MS_BIND, NULL));
	ASSERT_SUCC(mount(NULL, ALIAS, NULL, MS_REMOUNT | MS_BIND | MS_RDONLY,
			  NULL));
}

FN_TEST(readonly_bind_preserves_writable_source)
{
	ASSERT_ERRNO(open(ALIAS "/file", O_WRONLY), EROFS);

	int fd = ASSERT_SUCC(open(SOURCE "/file", O_RDWR));
	ASSERT_RES(pwrite(fd, CONTENT, sizeof(CONTENT) - 1, 0),
		   _ret == sizeof(CONTENT) - 1);
	ASSERT_SUCC(ftruncate(fd, sizeof(CONTENT) - 1));
	ASSERT_SUCC(close(fd));
}

// Existing files on a read-only mount must not be writable,
// even when their inode permissions allow writes.
FN_TEST(readonly_rejects_writable_opens_and_truncate)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(setgid(1000));
		ASSERT_SUCC(setuid(1000));

		const int flags[] = {
			O_WRONLY,
			O_RDWR,
			O_WRONLY | O_APPEND,
			O_WRONLY | O_CREAT,
			O_WRONLY | O_TRUNC,
			O_RDWR | O_TRUNC,
			O_RDONLY | O_TRUNC,
		};
		for (size_t i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
			ASSERT_RES(open(ALIAS "/file", flags[i], 0666),
				   _ret == -1 && errno == EROFS);
		}

		ASSERT_RES(truncate(ALIAS "/file", 0),
			   _ret == -1 && errno == EROFS);
		ASSERT_RES(truncate(ALIAS "/file", sizeof(CONTENT) - 1),
			   _ret == -1 && errno == EROFS);

		int fd = ASSERT_SUCC(open(ALIAS "/file", O_RDONLY));

		char buf[sizeof(CONTENT)] = { 0 };
		ASSERT_RES(read(fd, buf, sizeof(buf)),
			   _ret == sizeof(CONTENT) - 1);
		ASSERT_RES(memcmp(buf, CONTENT, sizeof(CONTENT) - 1),
			   _ret == 0);

		struct stat st = { 0 };
		ASSERT_RES(fstat(fd, &st),
			   _ret >= 0 && st.st_size == sizeof(CONTENT) - 1);

		ASSERT_SUCC(close(fd));

		exit(EXIT_SUCCESS);
	}

	int status = 0;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}

FN_TEST(readonly_allows_path_and_special_file_opens)
{
	int fd;

	fd = ASSERT_SUCC(open(ALIAS "/file", O_PATH | O_RDWR | O_TRUNC));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(ALIAS "/file", O_RDONLY | O_CREAT, 0666));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(ALIAS, O_RDONLY | O_DIRECTORY));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(ALIAS "/fifo", O_RDWR | O_NONBLOCK));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(ALIAS "/null", O_WRONLY));
	ASSERT_RES(write(fd, "x", 1), _ret == 1);
	ASSERT_SUCC(close(fd));

	ASSERT_ERRNO(open(ALIAS, O_WRONLY), EISDIR);
}

FN_TEST(readonly_rejects_xattr_changes)
{
	int fd = ASSERT_SUCC(open(ALIAS "/file", O_RDONLY));

	ASSERT_ERRNO(setxattr(ALIAS "/file", XATTR_NAME, "new", 3, 0), EROFS);
	ASSERT_ERRNO(lsetxattr(ALIAS "/file", XATTR_NAME, "new", 3, 0), EROFS);
	ASSERT_ERRNO(fsetxattr(fd, XATTR_NAME, "new", 3, 0), EROFS);
	ASSERT_ERRNO(removexattr(ALIAS "/file", XATTR_NAME), EROFS);
	ASSERT_ERRNO(lremovexattr(ALIAS "/file", XATTR_NAME), EROFS);
	ASSERT_ERRNO(fremovexattr(fd, XATTR_NAME), EROFS);

	char value[sizeof(XATTR_VALUE)] = { 0 };
	ASSERT_RES(getxattr(ALIAS "/file", XATTR_NAME, value, sizeof(value)),
		   _ret == sizeof(XATTR_VALUE) - 1);
	ASSERT_RES(memcmp(value, XATTR_VALUE, sizeof(XATTR_VALUE) - 1),
		   _ret == 0);

	ASSERT_SUCC(close(fd));
}

FN_AFTER_ALL(remove_fixtures)
{
	ASSERT_SUCC(umount(ALIAS));

	ASSERT_SUCC(unlink(SOURCE "/file"));
	ASSERT_SUCC(unlink(SOURCE "/fifo"));
	ASSERT_SUCC(unlink(SOURCE "/null"));
	ASSERT_SUCC(umount(SOURCE));

	ASSERT_SUCC(rmdir(ALIAS));
	ASSERT_SUCC(rmdir(SOURCE));
}
