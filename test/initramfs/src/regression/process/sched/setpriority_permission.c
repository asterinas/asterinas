// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"
#include "../../common/by_subsystem/capability.h"

#define TEST_UID 5000

/* A negative nice value, including -1, can be a successful result. */
static int read_priority(id_t who)
{
	errno = 0;
	int priority = getpriority(PRIO_PROCESS, who);
	int error = errno;
	ASSERT(error == 0);
	return priority;
}

FN_TEST(setpriority_permissions)
{
	int ready[2];
	int proceed[2];
	char byte = 0;
	int original = read_priority(0);

	ASSERT_SUCC(pipe(ready));
	ASSERT_SUCC(pipe(proceed));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(close(ready[0]));
		ASSERT_SUCC(close(proceed[1]));

		ASSERT_SUCC(setresgid(TEST_UID, TEST_UID, TEST_UID));
		ASSERT_SUCC(setresuid(TEST_UID, TEST_UID, TEST_UID));

		ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 10));
		ASSERT_ERRNO(setpriority(PRIO_PROCESS, getppid(), 19), EPERM);

		ASSERT_RES(write(ready[1], &byte, 1), _ret == 1);
		ASSERT_RES(read(proceed[0], &byte, 1), _ret == 1);

		ASSERT_SUCC(close(ready[1]));
		ASSERT_SUCC(close(proceed[0]));
		_exit(EXIT_SUCCESS);
	}

	ASSERT_SUCC(close(ready[1]));
	ASSERT_SUCC(close(proceed[0]));

	ASSERT_RES(read(ready[0], &byte, 1), _ret == 1);

	ASSERT(read_priority(0) == original);
	ASSERT(read_priority(pid) == 10);

	ASSERT_SUCC(setpriority(PRIO_PROCESS, pid, 19));
	ASSERT(read_priority(pid) == 19);

	ASSERT_RES(write(proceed[1], &byte, 1), _ret == 1);

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);

	ASSERT_SUCC(close(ready[0]));
	ASSERT_SUCC(close(proceed[1]));
}

FN_TEST(setpriority_capability)
{
	struct rlimit64 limit = {
		.rlim_cur = 8, /* soft: prio=8, nice=12 */
		.rlim_max = 12, /* hard: prio=12, nice=8 */
	};

	ASSERT_SUCC(setrlimit64(RLIMIT_NICE, &limit));

	/* Decreasing the nice value is always okay with CAP_SYS_NICE. */
	ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 14));
	ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 10));
	ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 6));

	ASSERT(read_priority(0) == 6);

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		drop_capability(CAP_SYS_NICE);

		/* Increasing the nice value is always okay. */
		ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 6));
		ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 10));
		ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 14));

		/* Decreasing the nice value may not be okay without CAP_SYS_NICE. */
		ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 13));
		ASSERT_SUCC(setpriority(PRIO_PROCESS, 0, 12));
		ASSERT_ERRNO(setpriority(PRIO_PROCESS, 0, 11), EACCES);

		ASSERT(read_priority(0) == 12);

		exit(EXIT_SUCCESS);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}
