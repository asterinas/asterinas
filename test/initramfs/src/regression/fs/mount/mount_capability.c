// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/by_subsystem/capability.h"
#include <sched.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define MOUNT_SOURCE "/tmp/cap_mount_source"
#define MOUNT_TARGET "/tmp/cap_mount_target"

FN_BEFORE_ALL(init)
{
	ASSERT_SUCC(unshare(CLONE_NEWNS));
	ASSERT_SUCC(mount(NULL, "/", NULL, MS_PRIVATE | MS_REC, NULL));
	ASSERT_SUCC(mkdir(MOUNT_SOURCE, 0755));
	ASSERT_SUCC(mkdir(MOUNT_TARGET, 0755));
	ASSERT_SUCC(mount("tmpfs", MOUNT_SOURCE, "tmpfs", 0, NULL));
}

static void check_mount_denied(void)
{
	ASSERT_ERRNO(mount("tmpfs", MOUNT_TARGET, "tmpfs", 0, NULL), EPERM);
	ASSERT_ERRNO(mount(NULL, MOUNT_SOURCE, NULL, MS_REMOUNT | MS_RDONLY,
			   NULL),
		     EPERM);
	ASSERT_ERRNO(mount(NULL, MOUNT_SOURCE, NULL,
			   MS_REMOUNT | MS_BIND | MS_RDONLY, NULL),
		     EPERM);
	ASSERT_ERRNO(mount(MOUNT_SOURCE, MOUNT_TARGET, NULL, MS_BIND, NULL),
		     EPERM);
	ASSERT_ERRNO(mount(MOUNT_SOURCE, MOUNT_TARGET, NULL, MS_MOVE, NULL),
		     EPERM);
	ASSERT_ERRNO(mount(NULL, MOUNT_SOURCE, NULL, MS_SHARED, NULL), EPERM);
	ASSERT_ERRNO(umount(MOUNT_SOURCE), EPERM);
	ASSERT_ERRNO(umount2(MOUNT_SOURCE, MNT_DETACH), EPERM);
	ASSERT_ERRNO(syscall(SYS_pivot_root, MOUNT_SOURCE, MOUNT_SOURCE),
		     EPERM);
	ASSERT_ERRNO(syscall(SYS_pivot_root, NULL, NULL), EPERM);
	ASSERT_ERRNO(mount("tmpfs", "/tmp/cap_mount_missing", "tmpfs", 0, NULL),
		     ENOENT);
	ASSERT_ERRNO(umount("/tmp/cap_mount_missing"), ENOENT);
}

FN_TEST(mount_requires_cap_sys_admin_even_for_root)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		drop_capability(CAP_SYS_ADMIN);
		check_mount_denied();
		_exit(EXIT_SUCCESS);
	}
	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}

FN_TEST(unprivileged_user_cannot_modify_root_mounts)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(setgid(1000));
		ASSERT_SUCC(setuid(1000));
		check_mount_denied();
		_exit(EXIT_SUCCESS);
	}
	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MOUNT_SOURCE));
	ASSERT_SUCC(rmdir(MOUNT_SOURCE));
	ASSERT_SUCC(rmdir(MOUNT_TARGET));
}
