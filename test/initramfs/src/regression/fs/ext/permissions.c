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
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/perm_test"
#define TEST_FILE BASE_DIR "/testfile"

FN_BEFORE_ALL(create_base_dir)
{
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
}

FN_TEST(chown_changes_owner)
{
	int fd = ASSERT_SUCC(creat(TEST_FILE, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(chown(TEST_FILE, 1000, 1000));

	struct stat st;
	ASSERT_RES(stat(TEST_FILE, &st),
		   st.st_uid == 1000 && st.st_gid == 1000);

	// Restore ownership to root before cleanup
	ASSERT_SUCC(chown(TEST_FILE, 0, 0));
	ASSERT_SUCC(unlink(TEST_FILE));
}

FN_TEST(chmod_changes_mode)
{
	int fd = ASSERT_SUCC(creat(TEST_FILE, 0644));
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(chmod(TEST_FILE, 0755));

	struct stat st;
	ASSERT_RES(stat(TEST_FILE, &st), (st.st_mode & 0777) == 0755);

	ASSERT_SUCC(unlink(TEST_FILE));
}

FN_TEST(write_updates_mtime)
{
	int fd = ASSERT_SUCC(open(TEST_FILE, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd));

	struct stat st1;
	ASSERT_SUCC(stat(TEST_FILE, &st1));

	// Sleep to ensure the timestamp advances
	sleep(1);

	fd = ASSERT_SUCC(open(TEST_FILE, O_WRONLY));
	ASSERT_RES(write(fd, "hello", 5), _ret == 5);
	ASSERT_SUCC(close(fd));

	struct stat st2;
	ASSERT_RES(stat(TEST_FILE, &st2), st2.st_mtime > st1.st_mtime);

	ASSERT_SUCC(unlink(TEST_FILE));
}

#define SUPP_GID 4242
#define FOREIGN_GID 4243
#define NON_OWNER_UID 1000

#define GROUP_RW_FILE BASE_DIR "/group_rw_other_none"
#define GROUP_R_FILE BASE_DIR "/group_r_other_w"
#define OTHER_W_FILE BASE_DIR "/foreign_group_other_w"

static void create_owned_file(const char *path, mode_t mode, gid_t gid)
{
	int fd = ASSERT_SUCC(creat(path, mode));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(chown(path, 0, gid));
	/* creat() applies the umask, so set the final mode explicitly. */
	ASSERT_SUCC(chmod(path, mode));
}

static void open_should_succeed(const char *path, int flags)
{
	int fd = ASSERT_SUCC(open(path, flags));
	ASSERT_SUCC(close(fd));
}

static void open_should_be_denied(const char *path, int flags)
{
	ASSERT_RES(open(path, flags), _ret == -1 && errno == EACCES);
}

static void probe_group_class(void)
{
	/* The group class applies through a supplementary group: 0660 grants
	 * read and write, so both are allowed. */
	open_should_succeed(GROUP_RW_FILE, O_RDWR);

	/* 0642 withholds write from the group and grants it to others.
	 * Falling through to the other class would let a group member
	 * write. */
	open_should_be_denied(GROUP_R_FILE, O_WRONLY);

	/* A file in a group the caller does not belong to still uses the
	 * other class, so this control must keep succeeding. */
	open_should_succeed(OTHER_W_FILE, O_WRONLY);
}

static void run_in_child_with_supplementary_group(void)
{
	gid_t groups[] = { SUPP_GID };

	ASSERT_SUCC(syscall(SYS_setgroups, 1, groups));
	ASSERT_SUCC(setresgid(NON_OWNER_UID, NON_OWNER_UID, NON_OWNER_UID));
	ASSERT_SUCC(setresuid(NON_OWNER_UID, NON_OWNER_UID, NON_OWNER_UID));
	probe_group_class();
}

FN_TEST(supplementary_group_selects_group_class)
{
	create_owned_file(GROUP_RW_FILE, 0660, SUPP_GID);
	create_owned_file(GROUP_R_FILE, 0642, SUPP_GID);
	create_owned_file(OTHER_W_FILE, 0602, FOREIGN_GID);

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		run_in_child_with_supplementary_group();
		_exit(0);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	ASSERT_SUCC(unlink(GROUP_RW_FILE));
	ASSERT_SUCC(unlink(GROUP_R_FILE));
	ASSERT_SUCC(unlink(OTHER_W_FILE));
}

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
