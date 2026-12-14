// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/assert.h"

#define FILENAME "/tmp/exec_test.stat"

static void check_stat(const char *path, pid_t expected_id)
{
	FILE *file = fopen(path, "r");
	ASSERT(file != NULL);

	int id, consumed = -1;
	// The PID alone counts as one conversion.
	// Only a matching command name lets `fscanf()` reach `%n`.
	ASSERT_RES(fscanf(file, "%d (execve_mt_child) %n", &id, &consumed),
		   _ret == 1 && id == expected_id && consumed != -1);
	ASSERT_SUCC(fclose(file));
}

int main(void)
{
	int pid = -1;
	int exit_code = -1;
	int pipefd = -1;

	FILE *file = fopen(FILENAME, "r");
	ASSERT(file != NULL);
	ASSERT_RES(fscanf(file, "%d %d %d", &pid, &exit_code, &pipefd),
		   _ret == 3);
	ASSERT_SUCC(fclose(file));
	ASSERT_SUCC(unlink(FILENAME));

	ASSERT_RES(getpid(), _ret == pid);
	ASSERT_RES(syscall(SYS_gettid), _ret == pid);

	if (pipefd != 0) {
		ASSERT_ERRNO(access("/proc/self/fd/100", F_OK), ENOENT);
		ASSERT_ERRNO(access("/proc/thread-self/fd/100", F_OK), ENOENT);
		ASSERT_ERRNO(close(pipefd), EBADF);
	}

	check_stat("/proc/self/stat", getpid());
	check_stat("/proc/thread-self/stat", syscall(SYS_gettid));

	return exit_code;
}
