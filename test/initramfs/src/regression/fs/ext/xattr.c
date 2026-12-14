// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/xattr.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/xattr_test"

static void ensure_base_dir(void)
{
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
}

FN_BEFORE_ALL(prepare_base_dir)
{
	ensure_base_dir();
}

FN_TEST(xattr_set_get_roundtrip)
{
	const char *path = BASE_DIR "/roundtrip";
	int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(setxattr(path, "user.test", "value123", 8, 0));

	char buf[64] = { 0 };
	ASSERT_RES(getxattr(path, "user.test", buf, sizeof(buf)),
		   _ret == 8 && strcmp(buf, "value123") == 0);

	ASSERT_SUCC(unlink(path));
}

// Currently, the `listxattr()` syscall in Asterinas only lists xattrs within
// one namespace ("Trusted" when running as root), so `user.*` xattrs are
// invisible. This is a VFS-level bug, not ext2-specific.
//
// TODO: Add some tests for xattr listing after this bug has been fixed.

FN_TEST(xattr_remove_enodata)
{
	const char *path = BASE_DIR "/removefile";
	int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(setxattr(path, "user.gone", "tmp", 3, 0));
	ASSERT_SUCC(removexattr(path, "user.gone"));

	char buf[64] = { 0 };
	ASSERT_ERRNO(getxattr(path, "user.gone", buf, sizeof(buf)), ENODATA);

	ASSERT_SUCC(unlink(path));
}

FN_TEST(xattr_nonexistent_enodata)
{
	const char *path = BASE_DIR "/noattr";
	int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	char buf[64] = { 0 };
	ASSERT_ERRNO(getxattr(path, "user.nonexistent", buf, sizeof(buf)),
		     ENODATA);

	ASSERT_SUCC(unlink(path));
}

FN_TEST(xattr_with_o_path_fd)
{
	const char *path = BASE_DIR "/opath";
	const char name[] = "user.test";
	int val = 1234;
	char buf[sizeof(val)];
	char list[sizeof(name)];

	int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	int opath_fd = ASSERT_SUCC(open(path, O_PATH));
	ASSERT_ERRNO(syscall(SYS_fsetxattr, opath_fd, name, &val, sizeof(val),
			     0),
		     EBADF);
	ASSERT_ERRNO(syscall(SYS_fgetxattr, opath_fd, name, buf, sizeof(buf)),
		     EBADF);
	ASSERT_ERRNO(syscall(SYS_flistxattr, opath_fd, list, sizeof(list)),
		     EBADF);
	ASSERT_ERRNO(syscall(SYS_fremovexattr, opath_fd, name), EBADF);
	ASSERT_SUCC(close(opath_fd));

	ASSERT_SUCC(unlink(path));
}

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
