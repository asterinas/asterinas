// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <unistd.h>
#include <sched.h>
#include <sys/stat.h>
#include <pthread.h>
#include <fcntl.h>

#include "../../common/test.h"

FN_TEST(invalid_flags)
{
	ASSERT_ERRNO(unshare(CLONE_CHILD_CLEARTID), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_CHILD_SETTID), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_DETACHED), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_IO), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_PARENT), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_PARENT_SETTID), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_PIDFD), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_PTRACE), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_SETTLS), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_UNTRACED), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_VFORK), EINVAL);
}

void *sleep_1s_thread(void *arg)
{
	sleep(1);

	return NULL;
}

FN_TEST(single_thread_flags)
{
	ASSERT_SUCC(unshare(CLONE_VM | CLONE_SIGHAND | CLONE_THREAD));

	pthread_t thread_id;
	ASSERT(pthread_create(&thread_id, NULL, sleep_1s_thread, NULL) == 0);

	ASSERT_ERRNO(unshare(CLONE_VM), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_SIGHAND), EINVAL);
	ASSERT_ERRNO(unshare(CLONE_THREAD), EINVAL);

	ASSERT(pthread_join(thread_id, NULL) == 0);

	// pthread_join() can return before the kernel finishes thread teardown.
	// Until then, unshare(CLONE_VM) may still fail with EINVAL.
	int result = unshare(CLONE_VM);
	for (int i = 0; i < 100 && result < 0 && errno == EINVAL; i++) {
		usleep(1000);
		result = unshare(CLONE_VM);
	}
	ASSERT(result == 0);
	ASSERT_SUCC(unshare(CLONE_SIGHAND));
	ASSERT_SUCC(unshare(CLONE_THREAD));
}

void *unshare_files_thread(void *arg)
{
	int test_fd = (int)(intptr_t)arg;

	ASSERT_SUCC(unshare(CLONE_FILES));
	ASSERT_SUCC(close(test_fd));

	return NULL;
}

FN_TEST(unshare_files)
{
	struct stat old_stdin_stat, old_stdout_stat, old_stderr_stat;
	struct stat new_stdin_stat, new_stdout_stat, new_stderr_stat;

	ASSERT_SUCC(fstat(STDIN_FILENO, &old_stdin_stat));
	ASSERT_SUCC(fstat(STDOUT_FILENO, &old_stdout_stat));
	ASSERT_SUCC(fstat(STDERR_FILENO, &old_stderr_stat));

	ASSERT_SUCC(unshare(CLONE_FILES));

	ASSERT_RES(fstat(STDIN_FILENO, &new_stdin_stat),
		   old_stdin_stat.st_ino == new_stdin_stat.st_ino);
	ASSERT_RES(fstat(STDOUT_FILENO, &new_stdout_stat),
		   old_stdout_stat.st_ino == new_stdout_stat.st_ino);
	ASSERT_RES(fstat(STDERR_FILENO, &new_stderr_stat),
		   old_stderr_stat.st_ino == new_stderr_stat.st_ino);

	const char *TEST_FILENAME = "/tmp/unshare_files_test.txt";
	pthread_t thread_id;
	struct stat stat1, stat2;
	int test_fd;

	test_fd = ASSERT_SUCC(
		open(TEST_FILENAME, O_CREAT | O_RDWR | O_TRUNC, 0644));
	ASSERT_SUCC(fstat(test_fd, &stat1));

	ASSERT(pthread_create(&thread_id, NULL, unshare_files_thread,
			      (void *)(intptr_t)test_fd) == 0);
	ASSERT(pthread_join(thread_id, NULL) == 0);

	ASSERT_RES(fstat(test_fd, &stat2), stat1.st_ino == stat2.st_ino);
	ASSERT_SUCC(close(test_fd));
	ASSERT_SUCC(unlink(TEST_FILENAME));
}

#define CWD_BUF_SIZE 1024
#define THREAD_CWD "/tmp"

void *unshare_fs_thread(void *arg)
{
	ASSERT_SUCC(unshare(CLONE_FS));

	ASSERT_SUCC(chdir(THREAD_CWD));
	ASSERT(getcwd((char *)arg, CWD_BUF_SIZE) != NULL);

	return NULL;
}

FN_TEST(unshare_fs)
{
	char cwd_buf1[CWD_BUF_SIZE], cwd_buf2[CWD_BUF_SIZE];
	pthread_t thread_id;

	ASSERT(getcwd(cwd_buf1, CWD_BUF_SIZE) != NULL &&
	       strcmp(cwd_buf1, THREAD_CWD) != 0);

	ASSERT(pthread_create(&thread_id, NULL, unshare_fs_thread,
			      (void *)cwd_buf2) == 0);

	ASSERT(pthread_join(thread_id, NULL) == 0 &&
	       strcmp(cwd_buf2, THREAD_CWD) == 0);

	ASSERT(getcwd(cwd_buf2, CWD_BUF_SIZE) != NULL &&
	       strcmp(cwd_buf1, cwd_buf2) == 0);
}
