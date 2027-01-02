// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fsuid.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "setid.h"

FN_TEST(setresuid_with_cap_setuid)
{
	int status;
	pid_t pid = TEST_SUCC(fork());

	if (pid == 0) {
		CHECK(setresuid(1000, 1001, 1002));
		CHECK_WITH(uids_match(1000, 1001, 1002, 1001), _ret);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);
}
END_TEST()

FN_TEST(setresuid_without_effective_cap_setuid)
{
	TEST_SUCC(setresuid(1000, 0, 1001));
	TEST_RES(setfsuid(1002), _ret == 0);
	drop_effective_capability(CAP_SETUID);
	TEST_RES(uids_match(1000, 0, 1001, 1002), _ret);

	TEST(setresuid(1003, 1001, 1000), EPERM, _ret == -1);
	TEST_RES(uids_match(1000, 0, 1001, 1002), _ret);
	TEST(setresuid(1001, 1003, 1000), EPERM, _ret == -1);
	TEST_RES(uids_match(1000, 0, 1001, 1002), _ret);
	TEST(setresuid(1001, 1000, 1003), EPERM, _ret == -1);
	TEST_RES(uids_match(1000, 0, 1001, 1002), _ret);

	TEST_SUCC(setresuid(1001, 1000, 0));
	TEST_RES(uids_match(1001, 1000, 0, 1000), _ret);
	TEST_SUCC(setresuid(1000, -1, 1001));
	TEST_RES(uids_match(1000, 1000, 1001, 1000), _ret);
	TEST_SUCC(setresuid(-1, 1001, -1));
	TEST_RES(uids_match(1000, 1001, 1001, 1001), _ret);

	TEST_RES(setfsuid(1000), _ret == 1001);
	TEST_RES(uids_match(1000, 1001, 1001, 1000), _ret);
	TEST_SUCC(setresuid(-1, -1, 1000));
	TEST_RES(uids_match(1000, 1001, 1000, 1001), _ret);
}
END_TEST()
