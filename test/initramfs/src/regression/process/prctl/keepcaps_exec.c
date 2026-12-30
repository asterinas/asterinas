// SPDX-License-Identifier: MPL-2.0

#include <linux/securebits.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define CHILD_ENV "CHECK_KEEPCAPS_AFTER_EXEC"

static const long preserved = SECBIT_KEEP_CAPS_LOCKED |
			      SECBIT_NO_CAP_AMBIENT_RAISE;

// After self-exec, check the securebits before `main()` forks a worker.
// Otherwise the checks would run in a child of the process under test.
static void __attribute__((constructor)) check_after_exec(void)
{
	if (!getenv(CHILD_ENV))
		return;

	ASSERT_RES(prctl(PR_GET_KEEPCAPS, 0L, 0L, 0L, 0L), _ret == 0);
	ASSERT_RES(prctl(PR_GET_SECUREBITS), _ret == preserved);
	ASSERT_ERRNO(prctl(PR_SET_KEEPCAPS, 1L, 0L, 0L, 0L), EPERM);
	ASSERT_RES(prctl(PR_GET_SECUREBITS), _ret == preserved);
	_exit(EXIT_SUCCESS);
}

FN_TEST(locked_keepcaps_across_exec)
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		char *const argv[] = { "keepcaps_exec", NULL };
		char *const envp[] = { CHILD_ENV "=1", NULL };
		long bits = preserved | SECBIT_KEEP_CAPS;

		ASSERT_SUCC(prctl(PR_SET_SECUREBITS, bits, 0L, 0L, 0L));
		ASSERT_RES(prctl(PR_GET_SECUREBITS), _ret == bits);
		ASSERT_SUCC(execve("/proc/self/exe", argv, envp));
	}
	ASSERT(wait_for_child_success(pid));
}
