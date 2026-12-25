// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/by_subsystem/capability.h"
#include <signal.h>
#include <sys/wait.h>
#include <unistd.h>

FN_TEST(kill_requires_cap_kill_for_other_uid)
{
	int ready_pipe[2];
	int release_pipe[2];
	pid_t pid;
	char ready_byte;
	int status;

	ASSERT_SUCC(pipe(ready_pipe));
	ASSERT_SUCC(pipe(release_pipe));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		char byte;

		ASSERT_SUCC(close(ready_pipe[0]));
		ASSERT_SUCC(close(release_pipe[1]));
		ASSERT_SUCC(setresgid(1000, 1000, 1000));
		ASSERT_SUCC(setresuid(1000, 1000, 1000));
		ASSERT_SUCC(write(ready_pipe[1], "r", 1));
		ASSERT_SUCC(close(ready_pipe[1]));
		ASSERT_SUCC(read(release_pipe[0], &byte, sizeof(byte)));
		ASSERT_SUCC(close(release_pipe[0]));
		_exit(EXIT_SUCCESS);
	}

	ASSERT_SUCC(close(ready_pipe[1]));
	ASSERT_SUCC(close(release_pipe[0]));
	ASSERT_SUCC(read(ready_pipe[0], &ready_byte, sizeof(ready_byte)));
	ASSERT_SUCC(close(ready_pipe[0]));

	ASSERT_SUCC(kill(pid, 0));

	drop_capability(CAP_KILL);
	ASSERT_ERRNO(kill(pid, 0), EPERM);

	ASSERT_SUCC(write(release_pipe[1], "x", 1));
	ASSERT_SUCC(close(release_pipe[1]));

	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}
