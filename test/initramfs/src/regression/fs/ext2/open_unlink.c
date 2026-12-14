// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define BASE_DIR "/ext2/open_unlink_test"
#define FILE_FORK BASE_DIR "/fork_file"
#define FILE_APPEND BASE_DIR "/append_file"

static void ensure_dir(const char *path)
{
	ASSERT(mkdir(path, 0755) >= 0 || errno == EEXIST);
}

static void remove_file_if_exists(const char *path)
{
	ASSERT(unlink(path) == 0 || errno == ENOENT);
}

FN_BEFORE_ALL(setup_base_dir)
{
	ensure_dir(BASE_DIR);
}

FN_TEST(fork_shares_fd_offset)
{
	remove_file_if_exists(FILE_FORK);

	int fd = ASSERT_SUCC(open(FILE_FORK, O_CREAT | O_RDWR, 0644));

	/* Parent writes "AAAA" at offset 0 */
	ASSERT_RES(write(fd, "AAAA", 4), _ret == 4);

	pid_t pid = ASSERT_RES(fork(), _ret >= 0);
	if (pid == 0) {
		/* Child: fd offset is 4, write "BB" */
		ASSERT_RES(write(fd, "BB", 2), _ret == 2);
		ASSERT_SUCC(close(fd));
		exit(0);
	}

	/* Parent: wait for child, then write "CC" at offset 6 */
	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_RES(write(fd, "CC", 2), _ret == 2);

	ASSERT_SUCC(close(fd));

	/* Reopen and verify contents */
	fd = ASSERT_SUCC(open(FILE_FORK, O_RDONLY));

	char buf[16] = { 0 };
	ASSERT_RES(read(fd, buf, sizeof(buf)), _ret == 8);
	ASSERT(memcmp(buf, "AAAABBCC", 8) == 0);

	ASSERT_SUCC(close(fd));
	remove_file_if_exists(FILE_FORK);
}

FN_TEST(append_two_writers)
{
	remove_file_if_exists(FILE_APPEND);

	int fd = ASSERT_SUCC(
		open(FILE_APPEND, O_APPEND | O_CREAT | O_WRONLY, 0644));

	pid_t pid = ASSERT_RES(fork(), _ret >= 0);
	if (pid == 0) {
		for (int i = 0; i < 10; i++)
			ASSERT_RES(write(fd, "CHILD\n", 6), _ret == 6);
		ASSERT_SUCC(close(fd));
		exit(0);
	}

	for (int i = 0; i < 10; i++)
		ASSERT_RES(write(fd, "PARENT", 6), _ret == 6);

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_SUCC(close(fd));

	/* Reopen and verify total length */
	fd = ASSERT_SUCC(open(FILE_APPEND, O_RDONLY));

	char buf[256] = { 0 };
	ASSERT_RES(read(fd, buf, sizeof(buf)), _ret == 120);

	ASSERT_SUCC(close(fd));
	remove_file_if_exists(FILE_APPEND);
}
