// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define BASE_DIR "/tmp/rename_directory_dac"
#define OLD_PARENT BASE_DIR "/old"
#define NEW_PARENT BASE_DIR "/new"
#define SOURCE_DIR OLD_PARENT "/source"
#define TARGET_DIR NEW_PARENT "/target"
#define MOVED_DIR NEW_PARENT "/source"
#define SAME_PARENT_MOVED_DIR OLD_PARENT "/source_renamed"
#define SOURCE_FILE OLD_PARENT "/file"
#define MOVED_FILE NEW_PARENT "/file"
#define NON_OWNER_UID 1000

static void remove_dir_if_exists(const char *path)
{
	ASSERT_RES(rmdir(path), _ret == 0 || errno == ENOENT);
}

static void remove_file_if_exists(const char *path)
{
	ASSERT_RES(unlink(path), _ret == 0 || errno == ENOENT);
}

static void cleanup_test_tree(void)
{
	remove_file_if_exists(MOVED_FILE);
	remove_file_if_exists(SOURCE_FILE);
	remove_dir_if_exists(SAME_PARENT_MOVED_DIR);
	remove_dir_if_exists(MOVED_DIR);
	remove_dir_if_exists(SOURCE_DIR);
	remove_dir_if_exists(TARGET_DIR);
	remove_dir_if_exists(OLD_PARENT);
	remove_dir_if_exists(NEW_PARENT);
	remove_dir_if_exists(BASE_DIR);
}

static void create_writable_parents(void)
{
	cleanup_test_tree();
	ASSERT_SUCC(mkdir(BASE_DIR, 0777));
	ASSERT_SUCC(mkdir(OLD_PARENT, 0777));
	ASSERT_SUCC(mkdir(NEW_PARENT, 0777));
	ASSERT_SUCC(chmod(BASE_DIR, 0777));
	ASSERT_SUCC(chmod(OLD_PARENT, 0777));
	ASSERT_SUCC(chmod(NEW_PARENT, 0777));
}

static void become_non_owner(void)
{
	ASSERT_SUCC(setresgid(NON_OWNER_UID, NON_OWNER_UID, NON_OWNER_UID));
	ASSERT_SUCC(setresuid(NON_OWNER_UID, NON_OWNER_UID, NON_OWNER_UID));
}

#define WAIT_FOR_SUCCESSFUL_CHILD(pid)                         \
	({                                                     \
		int status;                                    \
		ASSERT_RES(waitpid(pid, &status, 0),           \
			   _ret == pid && WIFEXITED(status) && \
				   WEXITSTATUS(status) == 0);  \
	})

FN_BEFORE_ALL(cleanup_before_tests)
{
	cleanup_test_tree();
}

FN_TEST(cross_parent_directory_rename_requires_source_write_permission)
{
	pid_t pid;

	create_writable_parents();
	ASSERT_SUCC(mkdir(SOURCE_DIR, 0755));
	ASSERT_SUCC(chmod(SOURCE_DIR, 0555));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_RES(rename(SOURCE_DIR, MOVED_DIR),
			   _ret == -1 && errno == EACCES);
		_exit(0);
	}
	WAIT_FOR_SUCCESSFUL_CHILD(pid);
	ASSERT_SUCC(access(SOURCE_DIR, F_OK));
	ASSERT_ERRNO(access(MOVED_DIR, F_OK), ENOENT);
	cleanup_test_tree();
}

FN_TEST(cross_parent_directory_rename_allows_writable_source)
{
	pid_t pid;

	create_writable_parents();
	ASSERT_SUCC(mkdir(SOURCE_DIR, 0755));
	ASSERT_SUCC(chmod(SOURCE_DIR, 0777));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_SUCC(rename(SOURCE_DIR, MOVED_DIR));
		_exit(0);
	}
	WAIT_FOR_SUCCESSFUL_CHILD(pid);
	ASSERT_ERRNO(access(SOURCE_DIR, F_OK), ENOENT);
	ASSERT_SUCC(access(MOVED_DIR, F_OK));
	cleanup_test_tree();
}

FN_TEST(same_parent_directory_rename_allows_readonly_source)
{
	pid_t pid;

	create_writable_parents();
	ASSERT_SUCC(mkdir(SOURCE_DIR, 0755));
	ASSERT_SUCC(chmod(SOURCE_DIR, 0555));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_SUCC(rename(SOURCE_DIR, SAME_PARENT_MOVED_DIR));
		_exit(0);
	}
	WAIT_FOR_SUCCESSFUL_CHILD(pid);
	ASSERT_ERRNO(access(SOURCE_DIR, F_OK), ENOENT);
	ASSERT_SUCC(access(SAME_PARENT_MOVED_DIR, F_OK));
	cleanup_test_tree();
}

FN_TEST(cross_parent_file_rename_allows_readonly_source)
{
	pid_t pid;
	int fd;

	create_writable_parents();
	fd = ASSERT_SUCC(open(SOURCE_FILE, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(chmod(SOURCE_FILE, 0444));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_SUCC(rename(SOURCE_FILE, MOVED_FILE));
		_exit(0);
	}
	WAIT_FOR_SUCCESSFUL_CHILD(pid);
	ASSERT_ERRNO(access(SOURCE_FILE, F_OK), ENOENT);
	ASSERT_SUCC(access(MOVED_FILE, F_OK));
	cleanup_test_tree();
}

FN_TEST(rename_exchange_requires_destination_directory_write_permission)
{
	pid_t pid;

	create_writable_parents();
	ASSERT_SUCC(mkdir(SOURCE_DIR, 0755));
	ASSERT_SUCC(mkdir(TARGET_DIR, 0755));
	ASSERT_SUCC(chmod(SOURCE_DIR, 0777));
	ASSERT_SUCC(chmod(TARGET_DIR, 0555));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_RES(syscall(SYS_renameat2, AT_FDCWD, SOURCE_DIR,
				   AT_FDCWD, TARGET_DIR, RENAME_EXCHANGE),
			   _ret == -1 && errno == EACCES);
		_exit(0);
	}
	WAIT_FOR_SUCCESSFUL_CHILD(pid);
	ASSERT_SUCC(access(SOURCE_DIR, F_OK));
	ASSERT_SUCC(access(TARGET_DIR, F_OK));
	cleanup_test_tree();
}
