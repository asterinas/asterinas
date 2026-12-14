// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define STICKY_DIR EXT_TEST_ROOT "/sticky_test"
#define STICKY_FILE STICKY_DIR "/rootfile"
#define STICKY_EMPTY_DIR STICKY_DIR "/emptydir"
#define STICKY_NONEMPTY_DIR STICKY_DIR "/nonemptydir"
#define STICKY_NONEMPTY_CHILD STICKY_NONEMPTY_DIR "/inner"

#define NON_OWNER_UID 1000

#define REMOVE_STICKY_TREE()                                \
	do {                                                \
		ASSERT_SUCC(unlink(STICKY_NONEMPTY_CHILD)); \
		ASSERT_SUCC(rmdir(STICKY_NONEMPTY_DIR));    \
		ASSERT_SUCC(rmdir(STICKY_EMPTY_DIR));       \
		ASSERT_SUCC(unlink(STICKY_FILE));           \
		ASSERT_SUCC(rmdir(STICKY_DIR));             \
	} while (0)

static void prepare_sticky_dir(void)
{
	ASSERT_SUCC(mkdir(STICKY_DIR, 0777));
	ASSERT_SUCC(chmod(STICKY_DIR, 01777));

	int fd = ASSERT_SUCC(creat(STICKY_FILE, 0644));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(mkdir(STICKY_EMPTY_DIR, 0755));
	ASSERT_SUCC(mkdir(STICKY_NONEMPTY_DIR, 0755));
	fd = ASSERT_SUCC(creat(STICKY_NONEMPTY_CHILD, 0644));
	ASSERT_SUCC(close(fd));
}

static void become_non_owner(void)
{
	ASSERT_SUCC(setresgid(NON_OWNER_UID, NON_OWNER_UID, NON_OWNER_UID));
	ASSERT_SUCC(setresuid(NON_OWNER_UID, NON_OWNER_UID, NON_OWNER_UID));
}

FN_TEST(unlink_in_sticky_dir_requires_ownership)
{
	prepare_sticky_dir();

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_RES(unlink(STICKY_FILE), _ret == -1 && errno == EPERM);
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	struct stat st;
	ASSERT_SUCC(stat(STICKY_FILE, &st));

	REMOVE_STICKY_TREE();
}

FN_TEST(rmdir_in_sticky_dir_requires_ownership)
{
	prepare_sticky_dir();

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_RES(rmdir(STICKY_EMPTY_DIR),
			   _ret == -1 && errno == EPERM);
		ASSERT_RES(rmdir(STICKY_NONEMPTY_DIR),
			   _ret == -1 && errno == EPERM);
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	struct stat st;
	ASSERT_SUCC(stat(STICKY_EMPTY_DIR, &st));

	REMOVE_STICKY_TREE();
}

FN_TEST(sticky_dir_allows_removing_own_entries)
{
	prepare_sticky_dir();

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		int fd = ASSERT_SUCC(
			open(STICKY_DIR "/ownfile", O_CREAT | O_WRONLY, 0644));
		ASSERT_SUCC(close(fd));
		ASSERT_SUCC(unlink(STICKY_DIR "/ownfile"));
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	REMOVE_STICKY_TREE();
}

FN_TEST(sticky_dir_does_not_affect_plain_directory)
{
	ASSERT_SUCC(mkdir(STICKY_DIR, 0777));
	ASSERT_SUCC(chmod(STICKY_DIR, 0777));
	int fd = ASSERT_SUCC(creat(STICKY_FILE, 0644));
	ASSERT_SUCC(close(fd));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		become_non_owner();
		ASSERT_RES(unlink(STICKY_FILE), _ret == 0);
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	ASSERT_SUCC(rmdir(STICKY_DIR));
}
