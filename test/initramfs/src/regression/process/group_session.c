// SPDX-License-Identifier: MPL-2.0

#include "../common/test.h"

#include <unistd.h>
#include <sys/wait.h>

static pid_t current;
static pid_t child1, child2;

FN_BEFORE_ALL(setup)
{
	ASSERT_SUCC(setpgid(0, 0));

	current = ASSERT_SUCC(getpid());

	if ((child1 = ASSERT_SUCC(fork())) == 0) {
		die_with_worker();
		sleep(60);
		exit(EXIT_FAILURE);
	}

	if ((child2 = ASSERT_SUCC(fork())) == 0) {
		die_with_worker();
		sleep(60);
		exit(EXIT_FAILURE);
	}
}

FN_TEST(setpgid_invalid)
{
	// Negative PIDs or PGIDs
	ASSERT_ERRNO(setpgid(-1, current), EINVAL);
	ASSERT_ERRNO(setpgid(current, -1), EINVAL);

	// Non-present process groups
	ASSERT_ERRNO(setpgid(child1, child2), EPERM);
	ASSERT_ERRNO(setpgid(child2, child1), EPERM);
	ASSERT_ERRNO(setpgid(child1, 0x3c3c3c3c), EPERM);
	ASSERT_ERRNO(setpgid(child2, 0x3c3c3c3c), EPERM);

	// Non-present processes
	ASSERT_ERRNO(setpgid(0x3c3c3c3c, current), ESRCH);
	ASSERT_ERRNO(setpgid(0x3c3c3c3c, current), ESRCH);

	// Non-current and non-child processes
	ASSERT_ERRNO(setpgid(getppid(), 0), ESRCH);
	ASSERT_ERRNO(setpgid(getppid(), 0x3c3c3c3c), ESRCH);
}

FN_TEST(setpgid_getpgid)
{
	//                   PGID       members
	//                     |           |
	//                     v           v
	// Process groups: [current] = { current, child1, child2 }

	ASSERT_SUCC(setpgid(0, 0));
	ASSERT_SUCC(setpgid(0, current));
	ASSERT_SUCC(setpgid(current, 0));
	ASSERT_SUCC(setpgid(current, getpid()));

	ASSERT_ERRNO(setpgid(child1, child2), EPERM);
	ASSERT_ERRNO(setpgid(child2, child1), EPERM);

	ASSERT_RES(getpgid(current), _ret == current);
	ASSERT_RES(getpgid(child1), _ret == current);
	ASSERT_RES(getpgid(child2), _ret == current);

	// Process groups: [current] = { current, child2 }, [child1] = { child1 }
	ASSERT_SUCC(setpgid(child1, 0));

	ASSERT_RES(getpgid(current), _ret == current);
	ASSERT_RES(getpgid(child1), _ret == child1);
	ASSERT_RES(getpgid(child2), _ret == current);

	// Process groups: [current] = { current }, [child1] = { child1, child2 }
	ASSERT_SUCC(setpgid(child2, child1));

	ASSERT_RES(getpgid(current), _ret == current);
	ASSERT_RES(getpgid(child1), _ret == child1);
	ASSERT_RES(getpgid(child2), _ret == child1);

	// Process groups: [current] = { current, child1 }, [child1] = { child2 }
	ASSERT_SUCC(setpgid(child1, current));

	ASSERT_RES(getpgid(current), _ret == current);
	ASSERT_RES(getpgid(child1), _ret == current);
	ASSERT_RES(getpgid(child2), _ret == child1);

	// Process groups: [current] = { current }, [child1] = { child1, child2 }
	ASSERT_SUCC(setpgid(child1, child1));

	ASSERT_RES(getpgid(current), _ret == current);
	ASSERT_RES(getpgid(child1), _ret == child1);
	ASSERT_RES(getpgid(child2), _ret == child1);
}

FN_TEST(setsid_group_leader)
{
	// Process groups: [current] = { current }, [child1] = { child1, child2 }

	ASSERT_ERRNO(setsid(), EPERM);

	// Process groups: [current] = { child1 }, [child1] = { current, child2 }
	ASSERT_SUCC(setpgid(child1, current));
	ASSERT_SUCC(setpgid(current, child1));

	ASSERT_RES(getpgid(current), _ret == child1);
	ASSERT_RES(getpgid(child1), _ret == current);
	ASSERT_RES(getpgid(child2), _ret == child1);

	ASSERT_ERRNO(setsid(), EPERM);
}

FN_TEST(setsid)
{
	// Process groups: [child1] = { current, child1, child2 }
	ASSERT_SUCC(setpgid(child1, child1));

	ASSERT_RES(getpgid(current), _ret == child1);
	ASSERT_RES(getpgid(child1), _ret == child1);
	ASSERT_RES(getpgid(child2), _ret == child1);

	// Process groups (old session): [child1] = { child1, child2 }
	// Process groups (new session): [current] = { current }
	ASSERT_RES(setsid(), _ret == current);

	// A fresh worker would also get EPERM as a process group leader,
	// even though it had never created a session.
	ASSERT_ERRNO(setsid(), EPERM);
}

// From now on, the current process and the child processes are in two sessions!

FN_TEST(setpgid_two_sessions)
{
	// Setting process groups in another session should never succeed

	ASSERT_ERRNO(setpgid(child1, child1), EPERM);
	ASSERT_ERRNO(setpgid(child2, child2), EPERM);

	ASSERT_ERRNO(setpgid(child1, current), EPERM);
	ASSERT_ERRNO(setpgid(child2, current), EPERM);

	ASSERT_ERRNO(setpgid(child2, child1), EPERM);
}

FN_TEST(getpgid_two_sessions)
{
	ASSERT_RES(getpgid(current), _ret == current);
	ASSERT_RES(getpgid(child1), _ret == child1);
	ASSERT_RES(getpgid(child2), _ret == child1);
}

FN_TEST(getsid_two_sessions)
{
	int old_sid;

	ASSERT_RES(getsid(current), _ret == current);

	old_sid = ASSERT_SUCC(getsid(child1));
	ASSERT_RES(getsid(child2), _ret == old_sid);
}

FN_TEST(getpgid_invalid)
{
	// Negative PIDs
	ASSERT_ERRNO(getpgid(-1), ESRCH);

	// Non-present processes
	ASSERT_ERRNO(getpgid(0x3c3c3c3c), ESRCH);
}

FN_TEST(getsid_invalid)
{
	// Negative PIDs
	ASSERT_ERRNO(getsid(-1), ESRCH);

	// Non-present processes
	ASSERT_ERRNO(getsid(0x3c3c3c3c), ESRCH);
}

FN_AFTER_ALL(kill_child)
{
	int status;
	ASSERT_SUCC(kill(child1, SIGKILL));
	ASSERT_RES(wait(&status), _ret == child1 && WIFSIGNALED(status) &&
					  WTERMSIG(status) == SIGKILL);

	ASSERT_SUCC(kill(child2, SIGKILL));
	ASSERT_RES(wait(&status), _ret == child2 && WIFSIGNALED(status) &&
					  WTERMSIG(status) == SIGKILL);
}
