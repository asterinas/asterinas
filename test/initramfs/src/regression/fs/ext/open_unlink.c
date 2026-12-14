// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/open_unlink_test"
#define FILE_FORK BASE_DIR "/fork_file"
#define FILE_APPEND BASE_DIR "/append_file"

FN_BEFORE_ALL(setup_base_dir)
{
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
}

FN_TEST(fork_shares_fd_offset)
{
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
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
	ASSERT_RES(write(fd, "CC", 2), _ret == 2);

	ASSERT_SUCC(close(fd));

	/* Reopen and verify contents */
	fd = ASSERT_SUCC(open(FILE_FORK, O_RDONLY));

	char buf[16] = { 0 };
	ASSERT_RES(read(fd, buf, sizeof(buf)),
		   _ret == 8 && memcmp(buf, "AAAABBCC", 8) == 0);

	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(FILE_FORK));
}

FN_TEST(append_two_writers)
{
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
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
	ASSERT_SUCC(close(fd));

	/* Reopen and verify total length */
	fd = ASSERT_SUCC(open(FILE_APPEND, O_RDONLY));

	char buf[256] = { 0 };
	ASSERT_RES(read(fd, buf, sizeof(buf)), _ret == 120);

	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(FILE_APPEND));
}

/* Closing the last unlinked handle must reclaim even unsynced allocations. */
FN_TEST(write_after_unlink_reclaims_unsynced_blocks)
{
	const char *path = BASE_DIR "/unsynced_file";
	struct statfs before;
#ifdef __asterinas__
	struct statfs allocated, after;
#endif
	ASSERT_SUCC(statfs(BASE_DIR, &before));
	int fd = ASSERT_SUCC(open(path, O_CREAT | O_RDWR, 0644));
	ASSERT_SUCC(unlink(path));
	ASSERT_RES(write(fd, "alive", 5), _ret == 5);
	char buffer[5];
	ASSERT_RES(pread(fd, buffer, sizeof(buffer), 0),
		   _ret == sizeof(buffer) &&
			   memcmp(buffer, "alive", sizeof(buffer)) == 0);
	/* FIXME: Linux may delay allocation and last-close accounting updates.
	 * Asterinas allocates buffered writes immediately. Keep these immediate
	 * accounting checks until delayed allocation/reclamation is supported.
	 */
#ifdef __asterinas__
	ASSERT_RES(statfs(BASE_DIR, &allocated),
		   allocated.f_bfree < before.f_bfree);
#endif
	ASSERT_SUCC(close(fd));
#ifdef __asterinas__
	ASSERT_RES(statfs(BASE_DIR, &after),
		   after.f_bfree == before.f_bfree &&
			   after.f_ffree == before.f_ffree);
#else
	/* The unlinked inode is no longer reachable on either system. */
	ASSERT_ERRNO(open(path, O_RDONLY), ENOENT);
#endif
}

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
