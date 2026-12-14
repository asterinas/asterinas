// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <dirent.h>
#include <fcntl.h>
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <linux/nsfs.h>
#include <linux/sched.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"

#define NS_DIR "/proc/self/ns"

/*
 * Supported namespace entries.
 *
 * `ns_files` lists the filenames under /proc/[pid]/ns/.
 * `ns_names` lists the names as they appear in readlink(2) output.
 *   - For most namespaces these are identical to `ns_files`.
 *   - For "pid_for_children" and "time_for_children", readlink(2) shows
 *     "pid" and "time" respectively (not applicable to the entries below,
 *     but noted here for future reference).
 * `clone_flags` lists the corresponding CLONE_NEW* flag for each entry.
 */
static const char *ns_files[] = { "cgroup", "ipc", "mnt", "user", "uts" };
static const char *ns_names[] = { "cgroup", "ipc", "mnt", "user", "uts" };
static const int clone_flags[] = {
	CLONE_NEWCGROUP, CLONE_NEWIPC, CLONE_NEWNS, CLONE_NEWUSER, CLONE_NEWUTS,
};
static const size_t ns_count = sizeof(ns_files) / sizeof(ns_files[0]);

#define DOT_DOTDOT_DIRENT_BUF_SIZE 48

struct linux_dirent64 {
	uint64_t d_ino;
	int64_t d_off;
	unsigned short d_reclen;
	unsigned char d_type;
	char d_name[];
};

/* -------------------------------------------------------------------------- */

/*
 * Verify basic filesystem semantics of namespace files:
 * access modes, read/write behaviour, poll events, stat, and seek.
 */
FN_TEST(common_fs_operations)
{
	char path[PATH_MAX];
	char buf[1];

	for (size_t i = 0; i < ns_count; i++) {
		snprintf(path, sizeof(path), "%s/%s", NS_DIR, ns_files[i]);

		/* Namespace files must not be opened for writing. */
		ASSERT_ERRNO(open(path, O_RDWR), EPERM);
		ASSERT_ERRNO(open(path, O_WRONLY), EPERM);

		int nsfd = ASSERT_SUCC(open(path, O_RDONLY));

		/* read(2) and write(2) are not supported. */
		ASSERT_ERRNO(read(nsfd, buf, 1), EINVAL);
		ASSERT_ERRNO(write(nsfd, buf, 1), EBADF);
		/* Regression coverage for zero-length `pread` on nsfs.
		 * Linux rejects it with `EINVAL` rather than `ESPIPE`.
		 */
		ASSERT_ERRNO(pread(nsfd, buf, 0, 0), EINVAL);
		ASSERT_ERRNO(pread(nsfd, buf, 1, 0), EINVAL);

		/* poll(2) should report IN, OUT, and RDNORM immediately. */
		struct pollfd pfd = {
			.fd = nsfd,
			.events = POLLIN | POLLOUT | POLLRDHUP | POLLPRI |
				  POLLRDNORM,
		};
		ASSERT_RES(poll(&pfd, 1, -1),
			   pfd.revents == (POLLIN | POLLOUT | POLLRDNORM));

		/* The file should appear as a regular file with mode 0444. */
		struct stat64 st;
		ASSERT_RES(fstat64(nsfd, &st), st.st_mode == (S_IFREG | 0444));

		/* Seeking is not supported. */
		ASSERT_ERRNO(lseek64(nsfd, 0, SEEK_SET), ESPIPE);

		ASSERT_SUCC(close(nsfd));
	}
}

/* -------------------------------------------------------------------------- */

/*
 * Verify that readlink(2) on a namespace symlink returns "<type>:[<ino>]".
 */
FN_TEST(readlink)
{
	char path[PATH_MAX];
	char link[256];

	for (size_t i = 0; i < ns_count; i++) {
		snprintf(path, sizeof(path), "%s/%s", NS_DIR, ns_files[i]);

		int nsfd = ASSERT_SUCC(open(path, O_RDONLY));

		struct stat st;
		ASSERT_SUCC(fstat(nsfd, &st));
		ASSERT_SUCC(close(nsfd));

		char expected[256];
		snprintf(expected, sizeof(expected), "%s:[%lu]", ns_names[i],
			 st.st_ino);

		memset(link, 0, sizeof(link));
		ASSERT_RES(readlink(path, link, sizeof(link) - 1),
			   strcmp(expected, link) == 0);
	}
}

/* -------------------------------------------------------------------------- */

/*
 * Verify namespace file accessibility for a zombie process.
 *
 * After a child exits but before it is fully reaped, its "pid" and "user"
 * namespace files should still be accessible, while others (e.g. "uts",
 * "mnt") should return ENOENT.
 */
FN_TEST(zombie_process)
{
	char path[PATH_MAX];

	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		/* Child: exit immediately to become a zombie. */
		exit(0);
	}

	/* Wait without reaping so the child remains a zombie. */
	ASSERT_SUCC(waitid(P_PID, pid, NULL, WNOWAIT | WEXITED));

	for (size_t i = 0; i < ns_count; i++) {
		snprintf(path, sizeof(path), "/proc/%d/ns/%s", pid,
			 ns_files[i]);

		/*
		 * "pid" and "user" namespaces are still reachable for a zombie;
		 * all other namespace files should have disappeared.
		 */
		if (strcmp(ns_files[i], "pid") == 0 ||
		    strcmp(ns_files[i], "user") == 0) {
			char link[256] = { 0 };
			ASSERT_SUCC(readlink(path, link, sizeof(link) - 1));

			int nsfd = ASSERT_SUCC(open(path, O_RDONLY));
			ASSERT_SUCC(close(nsfd));
		} else {
			ASSERT_ERRNO(open(path, O_RDONLY), ENOENT);
		}
	}

	/* Fully reap the child. */
	ASSERT_SUCC(waitpid(pid, NULL, 0));
}

/* -------------------------------------------------------------------------- */

/*
 * Exercise the NS_GET_* ioctl commands on every namespace type.
 */
FN_TEST(ioctl)
{
	char path[PATH_MAX];

	for (size_t i = 0; i < ns_count; i++) {
		snprintf(path, sizeof(path), "%s/%s", NS_DIR, ns_files[i]);
		int nsfd = ASSERT_SUCC(open(path, O_RDONLY));
		int is_user_ns = (strcmp(ns_files[i], "user") == 0);

		/*
		 * NS_GET_USERNS: returns the owning user namespace fd.
		 * For a user namespace itself this is not permitted.
		 */
		if (!is_user_ns) {
			int userns_fd = ASSERT_SUCC(ioctl(nsfd, NS_GET_USERNS));
			ASSERT_SUCC(close(userns_fd));
		} else {
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_USERNS), EPERM);
		}

		/*
		 * NS_GET_PARENT: returns the parent namespace fd.
		 * Non-hierarchical namespaces return EINVAL;
		 * the initial user namespace returns EPERM.
		 */
		if (!is_user_ns) {
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_PARENT), EINVAL);
		} else {
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_PARENT), EPERM);
		}

		/* NS_GET_NSTYPE: should match the corresponding clone flag. */
		ASSERT_RES(ioctl(nsfd, NS_GET_NSTYPE), _ret == clone_flags[i]);

		/*
		 * NS_GET_OWNER_UID: only valid for user namespaces.
		 * A NULL pointer should yield EFAULT.
		 */
		if (!is_user_ns) {
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_OWNER_UID), EINVAL);
		} else {
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_OWNER_UID, 0), EFAULT);

			uid_t uid;
			ASSERT_SUCC(ioctl(nsfd, NS_GET_OWNER_UID, &uid));
		}

		ASSERT_SUCC(close(nsfd));
	}
}

/* -------------------------------------------------------------------------- */

/*
 * Test setns(2) with the current process's own namespaces, an invalid fd,
 * and across a fork boundary.
 */
FN_TEST(setns)
{
	char path[PATH_MAX];

	/* Joining our own namespace should succeed (except for the user namespace). */
	for (size_t i = 0; i < ns_count; i++) {
		snprintf(path, sizeof(path), "%s/%s", NS_DIR, ns_files[i]);
		int nsfd = ASSERT_SUCC(open(path, O_RDONLY));

		if (strcmp(ns_files[i], "user") != 0) {
			ASSERT_SUCC(setns(nsfd, 0));
		} else {
			ASSERT_ERRNO(setns(nsfd, 0), EINVAL);
		}

		ASSERT_SUCC(close(nsfd));
	}

	/* An invalid fd must fail with EBADF. */
	ASSERT_ERRNO(setns(-1, 0), EBADF);

	/* A child process should be able to join its parent's UTS namespace. */
	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		snprintf(path, sizeof(path), "/proc/%d/ns/uts", getppid());
		int parent_ns = ASSERT_SUCC(open(path, O_RDONLY));
		ASSERT_SUCC(setns(parent_ns, 0));
		ASSERT_SUCC(close(parent_ns));
		exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
}

/* -------------------------------------------------------------------------- */

/*
 * Verify that /proc/self/fd/<nsfd> resolves to the same target as the
 * original /proc/self/ns/<type> symlink.
 */
FN_TEST(proc_fd_name)
{
	char path[PATH_MAX];
	char link_ns[256];
	char link_fd[256];

	for (size_t i = 0; i < ns_count; i++) {
		snprintf(path, sizeof(path), "%s/%s", NS_DIR, ns_files[i]);

		memset(link_ns, 0, sizeof(link_ns));
		ASSERT_SUCC(readlink(path, link_ns, sizeof(link_ns) - 1));

		int nsfd = ASSERT_SUCC(open(path, O_RDONLY));

		snprintf(path, sizeof(path), "/proc/self/fd/%d", nsfd);

		memset(link_fd, 0, sizeof(link_fd));
		ASSERT_RES(readlink(path, link_fd, sizeof(link_fd) - 1),
			   strcmp(link_ns, link_fd) == 0);

		ASSERT_SUCC(close(nsfd));
	}
}

/* -------------------------------------------------------------------------- */

static pid_t sys_clone3(struct clone_args *args)
{
	return syscall(SYS_clone3, args, sizeof(struct clone_args));
}

/*
 * Verify that a namespace outlives its creator as long as an open fd exists.
 *
 * A child is created in a new UTS namespace and then exits. The parent,
 * which still holds an nsfd obtained before the child exited, must be able
 * to query and join that namespace even after the child is reaped.
 */
FN_TEST(lifetime)
{
	struct clone_args args = {
		.flags = CLONE_NEWUTS,
		.exit_signal = SIGCHLD,
	};
	pid_t pid = ASSERT_SUCC(sys_clone3(&args));

	if (pid == 0) {
		sleep(1);
		exit(0);
	}

	/* Open the child's UTS namespace while it is still alive. */
	char path[PATH_MAX];
	snprintf(path, sizeof(path), "/proc/%d/ns/uts", pid);
	int nsfd = ASSERT_SUCC(open(path, O_RDONLY));

	ASSERT_RES(ioctl(nsfd, NS_GET_NSTYPE), _ret == CLONE_NEWUTS);
	int user_ns_fd = ASSERT_SUCC(ioctl(nsfd, NS_GET_USERNS));
	ASSERT_SUCC(close(user_ns_fd));

	/* Reap the child. */
	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	/*
	 * The namespace must still be usable via the held fd even though the
	 * child process no longer exists.
	 */
	ASSERT_RES(ioctl(nsfd, NS_GET_NSTYPE), _ret == CLONE_NEWUTS);
	user_ns_fd = ASSERT_SUCC(ioctl(nsfd, NS_GET_USERNS));
	ASSERT_SUCC(close(user_ns_fd));
	ASSERT_SUCC(setns(nsfd, 0));
	ASSERT_SUCC(setns(nsfd, CLONE_NEWUTS));

	ASSERT_SUCC(close(nsfd));
}

/* -------------------------------------------------------------------------- */

#define BIND_MOUNT_PATH_TEMPLATE "/tmp/test_%s_ns"

#define VERIFY_BIND_MOUNTED_NS(ns_file, expected_ns_type, bind_mount_path) \
	do {                                                               \
		int nsfd = ASSERT_SUCC(open(bind_mount_path, O_RDONLY));   \
                                                                           \
		ASSERT_RES(ioctl(nsfd, NS_GET_NSTYPE),                     \
			   _ret == (expected_ns_type));                    \
                                                                           \
		if (strcmp((ns_file), "user") == 0) {                      \
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_USERNS), EPERM);   \
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_OWNER_UID, 0),     \
				     EFAULT);                              \
                                                                           \
			uid_t uid;                                         \
			ASSERT_SUCC(ioctl(nsfd, NS_GET_OWNER_UID, &uid));  \
		} else {                                                   \
			int userns_fd =                                    \
				ASSERT_SUCC(ioctl(nsfd, NS_GET_USERNS));   \
			ASSERT_SUCC(close(userns_fd));                     \
                                                                           \
			ASSERT_ERRNO(ioctl(nsfd, NS_GET_OWNER_UID, NULL),  \
				     EINVAL);                              \
		}                                                          \
                                                                           \
		ASSERT_SUCC(close(nsfd));                                  \
	} while (0)

/*
 * Verify that non-mount namespace files can be bind-mounted and queried via
 * nsfs ioctls.
 */
FN_TEST(bind_mount_ns)
{
	ASSERT_SUCC(isolate_mount_namespace());

	char proc_ns_path[PATH_MAX];
	char bind_mount_path[PATH_MAX];

	for (size_t i = 0; i < ns_count; i++) {
		if (clone_flags[i] == CLONE_NEWNS)
			continue;

		snprintf(bind_mount_path, sizeof(bind_mount_path),
			 BIND_MOUNT_PATH_TEMPLATE, ns_files[i]);

		/* Ensure the mount-point file exists. */
		int tmp_fd = ASSERT_SUCC(open(
			bind_mount_path, O_CREAT | O_WRONLY | O_TRUNC, 0444));
		ASSERT_SUCC(close(tmp_fd));

		snprintf(proc_ns_path, sizeof(proc_ns_path), "/proc/self/ns/%s",
			 ns_files[i]);

		ASSERT_SUCC(mount(proc_ns_path, bind_mount_path, NULL, MS_BIND,
				  NULL));

		VERIFY_BIND_MOUNTED_NS(ns_files[i], clone_flags[i],
				       bind_mount_path);
		ASSERT_SUCC(umount(bind_mount_path));

		ASSERT_SUCC(unlink(bind_mount_path));
	}
}

/*
 * Verify bind-mounting behaviour for mount namespace files.
 *
 * Bind-mounting the current or an older mount namespace file should fail with
 * EINVAL, and bind-mounting a newer mount namespace file should succeed.
 */
FN_TEST(bind_mount_mnt_ns)
{
	ASSERT_SUCC(isolate_mount_namespace());

	char proc_ns_path[PATH_MAX];
	char bind_mount_path[PATH_MAX];
	int status;

	snprintf(bind_mount_path, sizeof(bind_mount_path),
		 BIND_MOUNT_PATH_TEMPLATE, "mnt");

	int tmp_fd = ASSERT_SUCC(
		open(bind_mount_path, O_CREAT | O_WRONLY | O_TRUNC, 0444));
	ASSERT_SUCC(close(tmp_fd));

	ASSERT_ERRNO(mount("/proc/self/ns/mnt", bind_mount_path, NULL, MS_BIND,
			   NULL),
		     EINVAL);

	struct clone_args args = {
		.flags = CLONE_NEWNS,
		.exit_signal = SIGCHLD,
	};
	pid_t child = ASSERT_SUCC(sys_clone3(&args));

	if (child == 0) {
		die_with_worker();
		while (1)
			sleep(1000);
		_exit(1);
	}

	pid_t older_ns_child = ASSERT_SUCC(sys_clone3(&args));

	if (older_ns_child == 0) {
		snprintf(proc_ns_path, sizeof(proc_ns_path), "/proc/%d/ns/mnt",
			 getppid());
		ASSERT_ERRNO(mount(proc_ns_path, bind_mount_path, NULL, MS_BIND,
				   NULL),
			     EINVAL);
		_exit(0);
	}

	ASSERT_RES(waitpid(older_ns_child, &status, 0),
		   _ret == older_ns_child && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);

	snprintf(proc_ns_path, sizeof(proc_ns_path), "/proc/%d/ns/mnt", child);
	ASSERT_SUCC(mount(proc_ns_path, bind_mount_path, NULL, MS_BIND, NULL));
	VERIFY_BIND_MOUNTED_NS("mnt", CLONE_NEWNS, bind_mount_path);
	ASSERT_SUCC(umount(bind_mount_path));

	ASSERT_SUCC(kill(child, SIGKILL));
	ASSERT_RES(waitpid(child, &status, 0),
		   _ret == child && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);

	ASSERT_SUCC(unlink(bind_mount_path));
}
#define BIND_MOUNT_PATH "/tmp/test_uts_ns"

/*
 * Verify that a bind-mounted namespace file remains functional even after
 * the owning process exits.
 *
 * A child is created in a new UTS namespace and sleeps. The parent
 * bind-mounts /proc/<child>/ns/uts to a path under /tmp, verifies that
 * ioctl(2) works on the mounted path, kills the child, waits for it to
 * exit, then verifies that ioctl(2) still works (the bind mount keeps
 * the namespace alive). Finally the mount is cleaned up.
 *
 * The bind mount should keep the namespace alive even after the creating
 * process exits, so the mounted path must continue to behave like an `nsfs`
 * file until it is unmounted.
 */
FN_TEST(bind_mount_ns_lifetime)
{
	ASSERT_SUCC(isolate_mount_namespace());

	char proc_ns_path[PATH_MAX];

	/* Ensure the mount-point file exists. */
	int tmp_fd =
		ASSERT_SUCC(open(BIND_MOUNT_PATH, O_CREAT | O_WRONLY, 0444));
	ASSERT_SUCC(close(tmp_fd));

	/* 1. Create a child in a new UTS namespace. */
	struct clone_args args = {
		.flags = CLONE_NEWUTS,
		.exit_signal = SIGCHLD,
	};
	pid_t child = ASSERT_SUCC(sys_clone3(&args));

	if (child == 0) {
		/* Child: sleep until killed. */
		die_with_worker();
		while (1)
			sleep(1000);
		_exit(1);
	}

	/* 2. Bind-mount /proc/<child>/ns/uts to BIND_MOUNT_PATH. */
	snprintf(proc_ns_path, sizeof(proc_ns_path), "/proc/%d/ns/uts", child);

	ASSERT_SUCC(mount(proc_ns_path, BIND_MOUNT_PATH, NULL, MS_BIND, NULL));

	/* 3. Verify ioctl works on the bind-mounted path while the child is alive. */
	int nsfd = ASSERT_SUCC(open(BIND_MOUNT_PATH, O_RDONLY));
	ASSERT_RES(ioctl(nsfd, NS_GET_NSTYPE), _ret == CLONE_NEWUTS);
	int userns_fd = ASSERT_SUCC(ioctl(nsfd, NS_GET_USERNS));
	ASSERT_SUCC(close(userns_fd));
	ASSERT_SUCC(close(nsfd));

	/* 4. Kill the child and wait for it to exit. */
	ASSERT_SUCC(kill(child, SIGKILL));
	int status;
	ASSERT_RES(waitpid(child, &status, 0),
		   _ret == child && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);

	/* 5. Verify ioctl still works after the child has exited.
	 *    The bind mount keeps the namespace alive. */
	nsfd = ASSERT_SUCC(open(BIND_MOUNT_PATH, O_RDONLY));
	ASSERT_RES(ioctl(nsfd, NS_GET_NSTYPE), _ret == CLONE_NEWUTS);
	userns_fd = ASSERT_SUCC(ioctl(nsfd, NS_GET_USERNS));
	ASSERT_SUCC(close(userns_fd));
	ASSERT_SUCC(close(nsfd));

	/* 6. Clean up: unmount and remove the mount point. */
	ASSERT_SUCC(umount(BIND_MOUNT_PATH));
	ASSERT_SUCC(unlink(BIND_MOUNT_PATH));
}

/*
 * Verify that mount namespace file bind mounts are not copied into a cloned
 * mount namespace.
 */
FN_TEST(clone_newns_skips_bind_mounted_mnt_ns)
{
	ASSERT_SUCC(isolate_mount_namespace());

	char proc_ns_path[PATH_MAX];
	char bind_mount_path[PATH_MAX];

	snprintf(bind_mount_path, sizeof(bind_mount_path),
		 BIND_MOUNT_PATH_TEMPLATE, "mnt_clone");

	int tmp_fd = ASSERT_SUCC(
		open(bind_mount_path, O_CREAT | O_WRONLY | O_TRUNC, 0444));
	ASSERT_SUCC(close(tmp_fd));

	struct clone_args args = {
		.flags = CLONE_NEWNS,
		.exit_signal = SIGCHLD,
	};
	pid_t holder = ASSERT_SUCC(sys_clone3(&args));

	if (holder == 0) {
		die_with_worker();
		while (1)
			sleep(1000);
		_exit(1);
	}

	snprintf(proc_ns_path, sizeof(proc_ns_path), "/proc/%d/ns/mnt", holder);
	ASSERT_SUCC(mount(proc_ns_path, bind_mount_path, NULL, MS_BIND, NULL));

	pid_t inspector = ASSERT_SUCC(fork());

	if (inspector == 0) {
		ASSERT_SUCC(unshare(CLONE_NEWNS));

		int nsfd = ASSERT_SUCC(open(bind_mount_path, O_RDONLY));
		ASSERT_ERRNO(ioctl(nsfd, NS_GET_NSTYPE), ENOTTY);
		ASSERT_SUCC(close(nsfd));
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(inspector, &status, 0),
		   _ret == inspector && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);

	ASSERT_SUCC(umount(bind_mount_path));
	ASSERT_SUCC(kill(holder, SIGKILL));
	ASSERT_RES(waitpid(holder, &status, 0),
		   _ret == holder && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
	ASSERT_SUCC(unlink(bind_mount_path));
}
/* -------------------------------------------------------------------------- */

/*
 * Verify that opening a namespace file with O_PATH yields an fd that
 * cannot be used for ioctl (EBADF is expected).
 */
FN_TEST(open_with_o_path)
{
	int nsfd = ASSERT_SUCC(open("/proc/self/ns/uts", O_PATH));
	char buf[1] = { 0 };
	struct iovec empty_iov = {
		.iov_base = buf,
		.iov_len = 0,
	};

	/* An O_PATH fd does not support ioctl. */
	ASSERT_ERRNO(ioctl(nsfd, NS_GET_NSTYPE), EBADF);
	ASSERT_ERRNO(ioctl(nsfd, NS_GET_USERNS), EBADF);
	ASSERT_ERRNO(ioctl(nsfd, NS_GET_PARENT), EBADF);

	ASSERT_ERRNO(pread(nsfd, buf, 0, 0), EBADF);
	ASSERT_ERRNO(pread(nsfd, buf, 1, 0), EBADF);
	ASSERT_ERRNO(pwrite(nsfd, buf, 0, 0), EBADF);
	ASSERT_ERRNO(pwrite(nsfd, buf, 1, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, nsfd, NULL, 0, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, nsfd, NULL, 0, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_preadv, nsfd, &empty_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(syscall(SYS_pwritev, nsfd, &empty_iov, 1, 0, 0), EBADF);
	ASSERT_ERRNO(lseek(nsfd, 0, SEEK_SET), EBADF);

	ASSERT_SUCC(close(nsfd));
}

/* -------------------------------------------------------------------------- */

/*
 * Verify that a stale `/proc/<pid>/ns` directory fd fails with ENOENT once
 * iteration advances past `.` and `..`.
 */
FN_TEST(stale_ns_dir_getdents_after_reap)
{
	char path[PATH_MAX];
	char buf[DOT_DOTDOT_DIRENT_BUF_SIZE];
	int status;

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		pause();
		_exit(1);
	}

	ASSERT_RES(snprintf(path, sizeof(path), "/proc/%d/ns", pid),
		   _ret > 0 && _ret < (int)sizeof(path));
	int dirfd = ASSERT_SUCC(open(path, O_RDONLY | O_DIRECTORY));

	ssize_t bytes = ASSERT_RES(
		syscall(SYS_getdents64, dirfd, buf, sizeof(buf)), _ret > 0);
	struct linux_dirent64 *first = (struct linux_dirent64 *)buf;
	struct linux_dirent64 *second =
		(struct linux_dirent64 *)(buf + first->d_reclen);

	ASSERT(first->d_reclen > 0 &&
	       (size_t)bytes == first->d_reclen + second->d_reclen);
	ASSERT(strcmp(first->d_name, ".") == 0);
	ASSERT(strcmp(second->d_name, "..") == 0);

	ASSERT_SUCC(kill(pid, SIGKILL));
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);

	ASSERT_ERRNO(syscall(SYS_getdents64, dirfd, buf, sizeof(buf)), ENOENT);
	ASSERT_SUCC(close(dirfd));
}
