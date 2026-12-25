// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define IOPRIO_WHO_PROCESS 1
#define IOPRIO_CLASS_SHIFT 13
#define IOPRIO_CLASS_RT 1
#define IOPRIO_CLASS_BE 2
#define TEST_UID 5000
#define BE_PRIORITY ((IOPRIO_CLASS_BE << IOPRIO_CLASS_SHIFT) | 4)
#define OTHER_BE_PRIORITY ((IOPRIO_CLASS_BE << IOPRIO_CLASS_SHIFT) | 3)
#define RT_PRIORITY ((IOPRIO_CLASS_RT << IOPRIO_CLASS_SHIFT) | 4)

FN_TEST(ioprio_set_permissions)
{
	int ready[2];
	int proceed[2];
	char byte = 0;
	long original =
		ASSERT_SUCC(syscall(SYS_ioprio_get, IOPRIO_WHO_PROCESS, 0));

	ASSERT_SUCC(
		syscall(SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, RT_PRIORITY));
	ASSERT_SUCC(syscall(SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, original));

	ASSERT_SUCC(pipe(ready));
	ASSERT_SUCC(pipe(proceed));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(close(ready[0]));
		ASSERT_SUCC(close(proceed[1]));

		ASSERT_SUCC(setresgid(TEST_UID, TEST_UID, TEST_UID));
		ASSERT_SUCC(setresuid(TEST_UID, TEST_UID, TEST_UID));

		ASSERT_SUCC(syscall(SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0,
				    BE_PRIORITY));
		ASSERT_RES(syscall(SYS_ioprio_set, IOPRIO_WHO_PROCESS,
				   getppid(), BE_PRIORITY),
			   _ret == -1 && errno == EPERM);
		ASSERT_RES(syscall(SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0,
				   RT_PRIORITY),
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

	ASSERT_RES(syscall(SYS_ioprio_get, IOPRIO_WHO_PROCESS, 0),
		   _ret == original);
	ASSERT_RES(syscall(SYS_ioprio_get, IOPRIO_WHO_PROCESS, pid),
		   _ret == BE_PRIORITY);

	ASSERT_SUCC(syscall(SYS_ioprio_set, IOPRIO_WHO_PROCESS, pid,
			    OTHER_BE_PRIORITY));
	ASSERT_RES(syscall(SYS_ioprio_get, IOPRIO_WHO_PROCESS, pid),
		   _ret == OTHER_BE_PRIORITY);

	ASSERT_RES(write(proceed[1], &byte, 1), _ret == 1);

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);

	ASSERT_SUCC(close(ready[0]));
	ASSERT_SUCC(close(proceed[1]));
}
