// SPDX-License-Identifier: MPL-2.0

#include <linux/securebits.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define CHILD_ENV "CHECK_KEEPCAPS_AFTER_EXEC"

FN_TEST(locked_keepcaps_across_exec)
{
	const long preserved = SECBIT_KEEP_CAPS_LOCKED |
			       SECBIT_NO_CAP_AMBIENT_RAISE;

	if (getenv(CHILD_ENV)) {
		ASSERT_RES(prctl(PR_GET_KEEPCAPS, 0L, 0L, 0L, 0L), _ret == 0);
		ASSERT_RES(prctl(PR_GET_SECUREBITS), _ret == preserved);
		TEST(prctl(PR_SET_KEEPCAPS, 1L, 0L, 0L, 0L), EPERM, _ret == -1);
		ASSERT_RES(prctl(PR_GET_SECUREBITS), _ret == preserved);
	} else {
		int status;
		pid_t pid = ASSERT_SUCC(fork());

		if (pid == 0) {
			char *const argv[] = { "keepcaps_exec", NULL };
			char *const envp[] = { CHILD_ENV "=1", NULL };
			long bits = preserved | SECBIT_KEEP_CAPS;

			ASSERT_SUCC(prctl(PR_SET_SECUREBITS, bits, 0L, 0L, 0L));
			ASSERT_RES(prctl(PR_GET_SECUREBITS), _ret == bits);
			ASSERT_SUCC(execve("/proc/self/exe", argv, envp));
		}
		ASSERT_RES(waitpid(pid, &status, 0),
			   _ret == pid && WIFEXITED(status) &&
				   WEXITSTATUS(status) == EXIT_SUCCESS);
	}
}
