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

FN_SETUP(init)
{
	struct stat original, current;

	CHECK(unshare(CLONE_NEWNS));
	CHECK(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL));

	// Use a fresh tmpfs because the underlying filesystem may not
	// support O_TMPFILE.
	CHECK_WITH(mkdtemp(dir), _ret != NULL);
	CHECK(mount("tmpfs", dir, "tmpfs", 0, NULL));

	snprintf(named, sizeof(named), "%s/file", dir);
	file = CHECK(open(named, O_CREAT | O_EXCL | O_RDWR, 0600));
	anon = CHECK(open(dir, O_TMPFILE | O_RDWR, 0600));

	snprintf(path, sizeof(path), "/proc/self/fd/%d", anon);

	// Ensure that the procfs path resolves to the anonymous file.
	CHECK(fstat(anon, &original));
	CHECK_WITH(stat(path, &current),
		   _ret == 0 && original.st_dev == current.st_dev &&
			   original.st_ino == current.st_ino);

	// Create a separate source mount for testing error precedence.
	snprintf(src, sizeof(src), "%s/src", dir);
	CHECK(mkdir(src, 0700));
	CHECK(mount("tmpfs", src, "tmpfs", 0, NULL));
	snprintf(src_file, sizeof(src_file), "%s/src/file", dir);
	int fd = CHECK(open(src_file, O_CREAT | O_EXCL | O_RDWR, 0600));
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(bind_mount_rejects_anonymous_files)
{
	struct stat original, current;

	TEST_ERRNO(mount(named, path, NULL, MS_BIND, NULL), ENOENT);
	TEST_ERRNO(mount(path, named, NULL, MS_BIND, NULL), ENOENT);

	// The failed bind mounts must leave the named file unchanged.
	CHECK(fstat(file, &original));
	TEST_RES(stat(named, &current),
		 _ret == 0 && original.st_dev == current.st_dev &&
			 original.st_ino == current.st_ino);
}
END_TEST()

FN_TEST(bind_mount_file_type_error_precedence)
{
	// An anonymous target takes precedence over a type mismatch,
	// while an anonymous source does not.
	TEST_ERRNO(mount(src, path, NULL, MS_BIND, NULL), ENOENT);
	TEST_ERRNO(mount(path, src, NULL, MS_BIND, NULL), ENOTDIR);
}
END_TEST()

FN_SETUP(make_source_unbindable)
{
	CHECK(mount(NULL, src, NULL, MS_UNBINDABLE, NULL));
}
END_SETUP()

FN_TEST(bind_mount_unbindable_source_error_precedence)
{
	// An anonymous target also takes precedence over an unbindable
	// source mount when the file types match.
	TEST_ERRNO(mount(src_file, named, NULL, MS_BIND, NULL), EINVAL);
	TEST_ERRNO(mount(src_file, path, NULL, MS_BIND, NULL), ENOENT);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(src_file));
	CHECK(umount(src));
	CHECK(rmdir(src));

	CHECK(close(anon));
	CHECK(close(file));
	CHECK(unlink(named));
	CHECK(umount(dir));
	CHECK(rmdir(dir));
}
END_SETUP()
