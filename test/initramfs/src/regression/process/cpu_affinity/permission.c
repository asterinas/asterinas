// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <sched.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_UID 5000

FN_TEST(sched_setaffinity_permissions)
{
	cpu_set_t mask;
	int ready[2];
	int proceed[2];
	char byte = 0;

	ASSERT_SUCC(sched_getaffinity(0, sizeof(mask), &mask));

	ASSERT_SUCC(pipe(ready));
	ASSERT_SUCC(pipe(proceed));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(close(ready[0]));
		ASSERT_SUCC(close(proceed[1]));

		ASSERT_SUCC(setresgid(TEST_UID, TEST_UID, TEST_UID));
		ASSERT_SUCC(setresuid(TEST_UID, TEST_UID, TEST_UID));

		ASSERT_SUCC(sched_setaffinity(0, sizeof(mask), &mask));
		ASSERT_SUCC(sched_setaffinity(getpid(), sizeof(mask), &mask));

		ASSERT_RES(sched_setaffinity(getppid(), sizeof(mask), &mask),
			   _ret == -1 && errno == EPERM);

		ASSERT_RES(write(ready[1], &byte, 1), _ret == 1);
		ASSERT_RES(read(proceed[0], &byte, 1), _ret == 1);

		ASSERT_SUCC(close(ready[1]));
		ASSERT_SUCC(close(proceed[0]));
		_exit(EXIT_SUCCESS);
	}

	ASSERT_SUCC(close(ready[1]));
	ASSERT_SUCC(close(proceed[0]));

	ASSERT_RES(read(ready[0], &byte, 1), _ret == 1);

	ASSERT_SUCC(sched_setaffinity(pid, sizeof(mask), &mask));

	ASSERT_RES(write(proceed[1], &byte, 1), _ret == 1);

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);

	ASSERT_SUCC(close(ready[0]));
	ASSERT_SUCC(close(proceed[1]));
}
