// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <linux/stat.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"

static void ensure_dir(const char *path)
{
	ASSERT(mkdir(path, 0755) == 0 || errno == EEXIST);
}

static int create_detached_tmpfs(void)
{
	int fs_fd = ASSERT_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL,
			    NULL, 0));
	int mount_fd = ASSERT_SUCC(syscall(SYS_fsmount, fs_fd, 0, 0));
	ASSERT_SUCC(close(fs_fd));
	return mount_fd;
}

FN_TEST(fsopen_invalid_fsname)
{
	ASSERT_ERRNO(syscall(SYS_fsopen, "invalid_fs_name", 0), ENODEV);
	ASSERT_ERRNO(syscall(SYS_fsopen, "", 0), ENODEV);
}

FN_TEST(fsopen_null_fsname)
{
	ASSERT_ERRNO(syscall(SYS_fsopen, NULL, 0), EFAULT);
}

FN_TEST(fsopen_tmpfs)
{
	int fd = ASSERT_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	ASSERT_SUCC(close(fd));
}

FN_TEST(fsopen_cloexec)
{
	int fd = ASSERT_SUCC(syscall(SYS_fsopen, "tmpfs", FSOPEN_CLOEXEC));
	ASSERT_SUCC(close(fd));
}

FN_TEST(fsconfig_and_fsmount)
{
	int fs_fd = ASSERT_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING, "source",
			    "test_source", 0));
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL,
			    NULL, 0));
	int mount_fd =
		ASSERT_SUCC(syscall(SYS_fsmount, fs_fd, FSMOUNT_CLOEXEC, 0));
	ASSERT_RES(fcntl(mount_fd, F_GETFL), _ret == O_PATH);
	ASSERT_SUCC(close(mount_fd));
	ASSERT_SUCC(close(fs_fd));
}

FN_TEST(fsmount_fdinfo_matches_statx)
{
	int fs_fd = ASSERT_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL,
			    NULL, 0));
	int mount_fd = ASSERT_SUCC(syscall(SYS_fsmount, fs_fd, 0, 0));
	ASSERT_SUCC(close(fs_fd));

	struct statx stx = { 0 };
	ASSERT_SUCC(statx(mount_fd, "", AT_EMPTY_PATH, STATX_INO | STATX_MNT_ID,
			  &stx));
	ASSERT((stx.stx_mask & (STATX_INO | STATX_MNT_ID)) ==
	       (STATX_INO | STATX_MNT_ID));

	char path[64];
	ASSERT_RES(snprintf(path, sizeof(path), "/proc/self/fdinfo/%d",
			    mount_fd),
		   _ret > 0 && _ret < sizeof(path));
	FILE *info = fopen(path, "r");
	ASSERT(info != NULL);

	unsigned long long mnt_id = 0, ino = 0;
	ASSERT_RES(fscanf(info,
			  "pos:\t%*u\nflags:\t%*o\nmnt_id:\t%llu\nino:\t%llu",
			  &mnt_id, &ino),
		   _ret == 2);
	ASSERT(mnt_id == stx.stx_mnt_id);
	ASSERT(ino == stx.stx_ino);
	ASSERT_SUCC(fclose(info));

	ASSERT_SUCC(close(mount_fd));
}

FN_TEST(fsconfig_reconfigures_after_fsmount)
{
	int fs_fd = ASSERT_SUCC(syscall(SYS_fsopen, "tmpfs", FSOPEN_CLOEXEC));

	ASSERT_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_RECONFIGURE,
			     NULL, NULL, 0),
		     EBUSY);
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING,
			    "nr_inodes", "1024", 0));
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL,
			    NULL, 0));
	ASSERT_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING, "size",
			     "1048576", 0),
		     EBUSY);

	int mount_fd =
		ASSERT_SUCC(syscall(SYS_fsmount, fs_fd, FSMOUNT_CLOEXEC, 0));
	ASSERT_ERRNO(syscall(SYS_fsmount, fs_fd, FSMOUNT_CLOEXEC, 0), EBUSY);

	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING, "size",
			    "1048576", 0));
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_RECONFIGURE, NULL,
			    NULL, 0));
	ASSERT_SUCC(
		syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_FLAG, "ro", NULL, 0));
	ASSERT_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_RECONFIGURE, NULL,
			    NULL, 0));

	ASSERT_SUCC(close(mount_fd));
	ASSERT_SUCC(close(fs_fd));
}

FN_TEST(fsconfig_rejects_operations_after_creation_failure)
{
	int fs_fd = ASSERT_SUCC(syscall(SYS_fsopen, "ext2", FSOPEN_CLOEXEC));

	ASSERT_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL,
			     NULL, 0),
		     EINVAL);
	ASSERT_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_FLAG, "ro", NULL,
			     0),
		     EBUSY);

	ASSERT_SUCC(close(fs_fd));
}

FN_TEST(move_mount_flags_zero_nonempty_from_path)
{
	const char *src = "/tmp/move_mount_flags_zero_src";
	const char *dst = "/tmp/move_mount_flags_zero_dst";

	ASSERT_SUCC(isolate_mount_namespace());
	ensure_dir(src);
	ensure_dir(dst);
	ASSERT_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));

	ASSERT_SUCC(syscall(SYS_move_mount, AT_FDCWD, src, AT_FDCWD, dst, 0));

	ASSERT_SUCC(umount(dst));
	ASSERT_SUCC(rmdir(src));
	ASSERT_SUCC(rmdir(dst));
}

FN_TEST(move_mount_flags_zero_empty_from_path)
{
	const char *dst = "/tmp/move_mount_empty_without_flag_dst";

	ASSERT_SUCC(isolate_mount_namespace());
	ensure_dir(dst);
	int mount_fd = create_detached_tmpfs();

	ASSERT_ERRNO(syscall(SYS_move_mount, mount_fd, "", AT_FDCWD, dst, 0),
		     ENOENT);

	ASSERT_SUCC(close(mount_fd));
	ASSERT_SUCC(rmdir(dst));
}

FN_TEST(move_mount_empty_path_detached_mount)
{
	const char *dst = "/tmp/move_mount_empty_detached_dst";

	ASSERT_SUCC(isolate_mount_namespace());
	ensure_dir(dst);
	int mount_fd = create_detached_tmpfs();

	ASSERT_SUCC(syscall(SYS_move_mount, mount_fd, "", AT_FDCWD, dst,
			    MOVE_MOUNT_F_EMPTY_PATH));

	ASSERT_SUCC(close(mount_fd));
	ASSERT_SUCC(umount(dst));
	ASSERT_SUCC(rmdir(dst));
}

FN_TEST(move_mount_empty_path_nonempty_from_path)
{
	const char *src = "/tmp/move_mount_empty_flag_src";
	const char *dst = "/tmp/move_mount_empty_flag_dst";

	ASSERT_SUCC(isolate_mount_namespace());
	ensure_dir(src);
	ensure_dir(dst);
	ASSERT_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));

	ASSERT_SUCC(syscall(SYS_move_mount, AT_FDCWD, src, AT_FDCWD, dst,
			    MOVE_MOUNT_F_EMPTY_PATH));

	ASSERT_SUCC(umount(dst));
	ASSERT_SUCC(rmdir(src));
	ASSERT_SUCC(rmdir(dst));
}
