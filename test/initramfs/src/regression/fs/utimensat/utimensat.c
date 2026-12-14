// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#include <utime.h>

#include "../../common/test.h"

#define TEST_FILE "/tmp/utimensat_at_empty_path"

static int fd = -1;

FN_BEFORE_ALL(prepare)
{
	fd = ASSERT_SUCC(open(TEST_FILE, O_CREAT | O_RDWR | O_TRUNC, 0644));
}

FN_TEST(both_omitted_ignores_path_and_flags)
{
	struct timespec times[2] = {
		{ .tv_sec = 1234567899, .tv_nsec = UTIME_OMIT },
		{ .tv_sec = 1234567898, .tv_nsec = UTIME_OMIT },
	};
	ASSERT_SUCC(utimensat(AT_FDCWD, TEST_FILE, times, 0xdeadbeef));
	ASSERT_SUCC(utimensat(AT_FDCWD, "/tmp/nonexistent_file", times, 0));
}

FN_TEST(at_empty_path_updates_times)
{
	struct timespec times[2] = {
		{ .tv_sec = 1234567890, .tv_nsec = 0 },
		{ .tv_sec = 1234567891, .tv_nsec = 0 },
	};
	ASSERT_SUCC(utimensat(fd, "", times, AT_EMPTY_PATH));

	struct stat st;
	ASSERT_RES(fstat(fd, &st), st.st_atim.tv_sec == 1234567890 &&
					   st.st_mtim.tv_sec == 1234567891);
}

FN_TEST(empty_path_without_flag_returns_enoent)
{
	struct timespec times[2] = {
		{ .tv_sec = 1, .tv_nsec = 0 },
		{ .tv_sec = 1, .tv_nsec = 0 },
	};
	ASSERT_ERRNO(utimensat(fd, "", times, 0), ENOENT);
}

FN_TEST(legacy_null_pathname)
{
	struct timespec times[2] = {
		{ .tv_sec = 1000000000, .tv_nsec = 0 },
		{ .tv_sec = 1000000001, .tv_nsec = 0 },
	};
	ASSERT_SUCC(syscall(SYS_utimensat, fd, NULL, times, 0));

	struct stat st;
	ASSERT_RES(fstat(fd, &st), st.st_atim.tv_sec == 1000000000 &&
					   st.st_mtim.tv_sec == 1000000001);
}

FN_TEST(legacy_null_pathname_with_nonzero_flag_returns_einval)
{
	struct timespec times[2] = {
		{ .tv_sec = 1, .tv_nsec = 0 },
		{ .tv_sec = 1, .tv_nsec = 0 },
	};
	ASSERT_ERRNO(syscall(SYS_utimensat, fd, NULL, times,
			     AT_SYMLINK_NOFOLLOW),
		     EINVAL);
}

FN_TEST(legacy_null_pathname_with_o_path_returns_ebadf)
{
	int opath_fd = ASSERT_SUCC(open(TEST_FILE, O_PATH));
	struct timespec times[2] = {
		{ .tv_sec = 10, .tv_nsec = 0 },
		{ .tv_sec = 20, .tv_nsec = 0 },
	};

	ASSERT_ERRNO(syscall(SYS_utimensat, opath_fd, NULL, times, 0), EBADF);
	ASSERT_SUCC(syscall(SYS_utimensat, opath_fd, "", times, AT_EMPTY_PATH));

	ASSERT_SUCC(close(opath_fd));
}

FN_TEST(at_empty_path_on_o_path_symlink_updates_symlink)
{
	const char *symlink_path = "/tmp/utimensat_symlink";
	ASSERT_SUCC(symlink(TEST_FILE, symlink_path));
	int sym_fd = ASSERT_SUCC(open(symlink_path, O_PATH | O_NOFOLLOW));

	struct timespec times[2] = {
		{ .tv_sec = 1500000000, .tv_nsec = 0 },
		{ .tv_sec = 1500000001, .tv_nsec = 0 },
	};
	ASSERT_SUCC(utimensat(sym_fd, "", times,
			      AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW));

	struct stat sym_st;
	ASSERT_RES(fstatat(AT_FDCWD, symlink_path, &sym_st,
			   AT_SYMLINK_NOFOLLOW),
		   sym_st.st_atim.tv_sec == 1500000000 &&
			   sym_st.st_mtim.tv_sec == 1500000001);

	ASSERT_SUCC(close(sym_fd));
	ASSERT_SUCC(unlink(symlink_path));
}

#define TEST_UID 1000

static void become_user(uid_t uid)
{
	ASSERT_SUCC(setresgid(uid, uid, uid));
	ASSERT_SUCC(setresuid(uid, uid, uid));
}

static int child_exit_ok(pid_t pid)
{
	int status;

	return waitpid(pid, &status, 0) == pid && WIFEXITED(status) &&
	       WEXITSTATUS(status) == EXIT_SUCCESS;
}

FN_TEST(non_owner_without_write_cannot_touch)
{
	ASSERT_SUCC(chown(TEST_FILE, 0, 0));
	ASSERT_SUCC(chmod(TEST_FILE, 0644));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_user(TEST_UID);
		ASSERT_RES(utime(TEST_FILE, NULL),
			   _ret == -1 && errno == EACCES);
		_exit(EXIT_SUCCESS);
	}
	ASSERT_RES(child_exit_ok(pid), _ret);
}

FN_TEST(non_owner_with_write_can_touch)
{
	ASSERT_SUCC(chown(TEST_FILE, 0, 0));
	ASSERT_SUCC(chmod(TEST_FILE, 0666));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_user(TEST_UID);
		ASSERT_SUCC(utime(TEST_FILE, NULL));
		_exit(EXIT_SUCCESS);
	}
	ASSERT_RES(child_exit_ok(pid), _ret);
}

FN_TEST(owner_without_write_can_touch)
{
	ASSERT_SUCC(chown(TEST_FILE, TEST_UID, TEST_UID));
	ASSERT_SUCC(chmod(TEST_FILE, 0444));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_user(TEST_UID);
		ASSERT_SUCC(utime(TEST_FILE, NULL));
		_exit(EXIT_SUCCESS);
	}
	ASSERT_RES(child_exit_ok(pid), _ret);
}

FN_TEST(two_utime_now_values_are_a_touch_request)
{
	struct timespec times[2] = {
		{ .tv_sec = 0, .tv_nsec = UTIME_NOW },
		{ .tv_sec = 0, .tv_nsec = UTIME_NOW },
	};

	ASSERT_SUCC(chown(TEST_FILE, 0, 0));
	ASSERT_SUCC(chmod(TEST_FILE, 0644));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_user(TEST_UID);
		ASSERT_RES(utimensat(AT_FDCWD, TEST_FILE, times, 0),
			   _ret == -1 && errno == EACCES);
		_exit(EXIT_SUCCESS);
	}
	ASSERT_RES(child_exit_ok(pid), _ret);
}

FN_TEST(non_owner_cannot_set_explicit_times)
{
	struct timespec times[2] = {
		{ .tv_sec = 100, .tv_nsec = 0 },
		{ .tv_sec = 200, .tv_nsec = 0 },
	};

	ASSERT_SUCC(chown(TEST_FILE, 0, 0));
	ASSERT_SUCC(chmod(TEST_FILE, 0666));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_user(TEST_UID);
		ASSERT_RES(utimensat(AT_FDCWD, TEST_FILE, times, 0),
			   _ret == -1 && errno == EPERM);
		_exit(EXIT_SUCCESS);
	}
	ASSERT_RES(child_exit_ok(pid), _ret);
}

FN_TEST(cap_fowner_can_set_explicit_times)
{
	struct timespec times[2] = {
		{ .tv_sec = 100, .tv_nsec = 0 },
		{ .tv_sec = 200, .tv_nsec = 0 },
	};

	/* The regression test process is root but not this inode's owner. */
	ASSERT_SUCC(chown(TEST_FILE, TEST_UID, TEST_UID));
	ASSERT_SUCC(chmod(TEST_FILE, 0000));
	ASSERT_SUCC(utimensat(AT_FDCWD, TEST_FILE, times, 0));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(TEST_FILE));
}
