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
	ASSERT_RES(mount("tmpfs", MOUNT_TARGET, "tmpfs", 0, NULL),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(mount(NULL, MOUNT_SOURCE, NULL, MS_REMOUNT | MS_RDONLY,
			 NULL),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(mount(NULL, MOUNT_SOURCE, NULL,
			 MS_REMOUNT | MS_BIND | MS_RDONLY, NULL),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(mount(MOUNT_SOURCE, MOUNT_TARGET, NULL, MS_BIND, NULL),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(mount(MOUNT_SOURCE, MOUNT_TARGET, NULL, MS_MOVE, NULL),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(mount(NULL, MOUNT_SOURCE, NULL, MS_SHARED, NULL),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(umount(MOUNT_SOURCE), _ret == -1 && errno == EPERM);
	ASSERT_RES(umount2(MOUNT_SOURCE, MNT_DETACH),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(syscall(SYS_pivot_root, MOUNT_SOURCE, MOUNT_SOURCE),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(syscall(SYS_pivot_root, NULL, NULL),
		   _ret == -1 && errno == EPERM);
	ASSERT_RES(mount("tmpfs", "/tmp/cap_mount_missing", "tmpfs", 0, NULL),
		   _ret == -1 && errno == ENOENT);
	ASSERT_RES(umount("/tmp/cap_mount_missing"),
		   _ret == -1 && errno == ENOENT);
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
