// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <linux/sched/types.h>
#include <sched.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_UID 5000

FN_TEST(sched_set_permissions)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		struct sched_param param = { .sched_priority = 0 };
		struct sched_attr attr = {
			.size = sizeof(attr),
			.sched_policy = SCHED_OTHER,
		};

		ASSERT_SUCC(sched_setparam(getppid(), &param));
		ASSERT_SUCC(sched_setscheduler(getppid(), SCHED_OTHER, &param));
		ASSERT_SUCC(syscall(SYS_sched_setattr, getppid(), &attr, 0));

		ASSERT_SUCC(setgid(TEST_UID));
		ASSERT_SUCC(setuid(TEST_UID));

		ASSERT_SUCC(sched_setparam(0, &param));
		ASSERT_SUCC(sched_setscheduler(0, SCHED_OTHER, &param));
		ASSERT_SUCC(syscall(SYS_sched_setattr, 0, &attr, 0));

		ASSERT_RES(sched_setparam(getppid(), &param),
			   _ret == -1 && errno == EPERM);
		ASSERT_RES(sched_setscheduler(getppid(), SCHED_OTHER, &param),
			   _ret == -1 && errno == EPERM);
		ASSERT_RES(syscall(SYS_sched_setattr, getppid(), &attr, 0),
			   _ret == -1 && errno == EPERM);

		_exit(EXIT_SUCCESS);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);

	ASSERT_RES(sched_getscheduler(0), _ret == SCHED_OTHER);
}
