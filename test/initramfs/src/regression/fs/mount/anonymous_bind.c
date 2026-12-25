// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

static char dir[] = "/tmp/anonymous_bind_XXXXXX";
static char named[128];
static char src[128];
static char src_file[128];
static char path[64];
static int file;
static int anon;

FN_BEFORE_ALL(init)
{
	struct stat original, current;

	ASSERT_SUCC(unshare(CLONE_NEWNS));
	ASSERT_SUCC(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL));

	// Use a fresh tmpfs because the underlying filesystem may not
	// support O_TMPFILE.
	ASSERT_RES(mkdtemp(dir), _ret != NULL);
	ASSERT_SUCC(mount("tmpfs", dir, "tmpfs", 0, NULL));

	snprintf(named, sizeof(named), "%s/file", dir);
	file = ASSERT_SUCC(open(named, O_CREAT | O_EXCL | O_RDWR, 0600));
	anon = ASSERT_SUCC(open(dir, O_TMPFILE | O_RDWR, 0600));

	snprintf(path, sizeof(path), "/proc/self/fd/%d", anon);

	// Ensure that the procfs path resolves to the anonymous file.
	ASSERT_SUCC(fstat(anon, &original));
	ASSERT_RES(stat(path, &current),
		   _ret == 0 && original.st_dev == current.st_dev &&
			   original.st_ino == current.st_ino);

	// Create a separate source mount for testing error precedence.
	snprintf(src, sizeof(src), "%s/src", dir);
	ASSERT_SUCC(mkdir(src, 0700));
	ASSERT_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));
	snprintf(src_file, sizeof(src_file), "%s/src/file", dir);
	int fd = ASSERT_SUCC(open(src_file, O_CREAT | O_EXCL | O_RDWR, 0600));
	ASSERT_SUCC(close(fd));
}

FN_TEST(bind_mount_rejects_anonymous_files)
{
	struct stat original, current;

	ASSERT_ERRNO(mount(named, path, NULL, MS_BIND, NULL), ENOENT);
	ASSERT_ERRNO(mount(path, named, NULL, MS_BIND, NULL), ENOENT);

	// The failed bind mounts must leave the named file unchanged.
	ASSERT_SUCC(fstat(file, &original));
	ASSERT_RES(stat(named, &current),
		   _ret == 0 && original.st_dev == current.st_dev &&
			   original.st_ino == current.st_ino);
}

FN_TEST(bind_mount_file_type_error_precedence)
{
	// An anonymous target takes precedence over a type mismatch,
	// while an anonymous source does not.
	ASSERT_ERRNO(mount(src, path, NULL, MS_BIND, NULL), ENOENT);
	ASSERT_ERRNO(mount(path, src, NULL, MS_BIND, NULL), ENOTDIR);
}

FN_BEFORE_ALL(make_source_unbindable)
{
	ASSERT_SUCC(mount(NULL, src, NULL, MS_UNBINDABLE, NULL));
}

FN_TEST(bind_mount_unbindable_source_error_precedence)
{
	// An anonymous target also takes precedence over an unbindable
	// source mount when the file types match.
	ASSERT_ERRNO(mount(src_file, named, NULL, MS_BIND, NULL), EINVAL);
	ASSERT_ERRNO(mount(src_file, path, NULL, MS_BIND, NULL), ENOENT);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(unlink(src_file));
	ASSERT_SUCC(umount(src));
	ASSERT_SUCC(rmdir(src));

	ASSERT_SUCC(close(anon));
	ASSERT_SUCC(close(file));
	ASSERT_SUCC(unlink(named));
	ASSERT_SUCC(umount(dir));
	ASSERT_SUCC(rmdir(dir));
}
