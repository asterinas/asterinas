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
	CHECK(mkdir(BASE_DIR, 0755));
}

FN_SETUP(prepare_base_dir)
{
	ensure_base_dir();
}
END_SETUP()

FN_TEST(xattr_set_get_roundtrip)
{
	const char *path = BASE_DIR "/roundtrip";
	int fd = TEST_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	TEST_SUCC(close(fd));

	TEST_SUCC(setxattr(path, "user.test", "value123", 8, 0));

	char buf[64] = { 0 };
	TEST_RES(getxattr(path, "user.test", buf, sizeof(buf)),
		 _ret == 8 && strcmp(buf, "value123") == 0);

	TEST_SUCC(unlink(path));
}
END_TEST()

// Currently, the `listxattr()` syscall in Asterinas only lists xattrs within
// one namespace ("Trusted" when running as root), so `user.*` xattrs are
// invisible. This is a VFS-level bug, not ext2-specific.
//
// TODO: Add some tests for xattr listing after this bug has been fixed.

FN_TEST(xattr_set_bad_flags_einval)
{
	const char *path = BASE_DIR "/badflags";
	const char *name = "user.badflags";
	char buf[64] = { 0 };
	int bad_signed = (int)0x80000000U;

	int fd = TEST_SUCC(open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644));
	TEST_SUCC(close(fd));

	/* Unknown high flag bits must be rejected instead of silently truncated. */
	TEST_ERRNO(syscall(SYS_setxattr, path, name, "abc", (size_t)3, 0x100),
		   EINVAL);
	TEST_ERRNO(getxattr(path, name, buf, sizeof(buf)), ENODATA);

	/* An existing attribute must not be replaced by a rejected call. */
	TEST_SUCC(setxattr(path, name, "old", 3, 0));
	TEST_ERRNO(syscall(SYS_setxattr, path, name, "new", (size_t)3, 0x100),
		   EINVAL);
	memset(buf, 0, sizeof(buf));
	TEST_RES(getxattr(path, name, buf, sizeof(buf)), _ret == 3);
	TEST_RES(strcmp(buf, "old"), _ret == 0);

	/* Sign-extended high bits are invalid as well. */
	TEST_ERRNO(syscall(SYS_setxattr, path, name, "new", (size_t)3,
			   bad_signed),
		   EINVAL);
	memset(buf, 0, sizeof(buf));
	TEST_RES(getxattr(path, name, buf, sizeof(buf)), _ret == 3);
	TEST_RES(strcmp(buf, "old"), _ret == 0);

	/* Valid flag semantics must be preserved. */
	TEST_ERRNO(setxattr(path, name, "new", 3, XATTR_CREATE), EEXIST);
	TEST_SUCC(removexattr(path, name));
	TEST_ERRNO(setxattr(path, name, "new", 3, XATTR_REPLACE), ENODATA);

	TEST_SUCC(unlink(path));
}
END_TEST()

FN_TEST(xattr_remove_enodata)
{
	const char *path = BASE_DIR "/removefile";
	int fd = TEST_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	TEST_SUCC(close(fd));

	TEST_SUCC(setxattr(path, "user.gone", "tmp", 3, 0));
	TEST_SUCC(removexattr(path, "user.gone"));

	char buf[64] = { 0 };
	TEST_ERRNO(getxattr(path, "user.gone", buf, sizeof(buf)), ENODATA);

	TEST_SUCC(unlink(path));
}
END_TEST()

FN_TEST(xattr_nonexistent_enodata)
{
	const char *path = BASE_DIR "/noattr";
	int fd = TEST_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	TEST_SUCC(close(fd));

	char buf[64] = { 0 };
	TEST_ERRNO(getxattr(path, "user.nonexistent", buf, sizeof(buf)),
		   ENODATA);

	TEST_SUCC(unlink(path));
}
END_TEST()

FN_TEST(xattr_with_o_path_fd)
{
	const char *path = BASE_DIR "/opath";
	const char name[] = "user.test";
	int val = 1234;
	char buf[sizeof(val)];
	char list[sizeof(name)];

	int fd = TEST_SUCC(open(path, O_CREAT | O_WRONLY, 0644));
	TEST_SUCC(close(fd));

	int opath_fd = TEST_SUCC(open(path, O_PATH));
	TEST_ERRNO(syscall(SYS_fsetxattr, opath_fd, name, &val, sizeof(val), 0),
		   EBADF);
	TEST_ERRNO(syscall(SYS_fgetxattr, opath_fd, name, buf, sizeof(buf)),
		   EBADF);
	TEST_ERRNO(syscall(SYS_flistxattr, opath_fd, list, sizeof(list)),
		   EBADF);
	TEST_ERRNO(syscall(SYS_fremovexattr, opath_fd, name), EBADF);
	TEST_SUCC(close(opath_fd));

	TEST_SUCC(unlink(path));
}
END_TEST()

FN_SETUP(cleanup_base_dir)
{
	CHECK(rmdir(BASE_DIR));
}
END_SETUP()
