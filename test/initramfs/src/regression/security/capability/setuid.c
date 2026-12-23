// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fsuid.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "setid.h"

FN_TEST(setuid_with_cap_setuid)
{
	int status;
	pid_t pid = CHECK(fork());

	if (pid == 0) {
		CHECK_WITH(setfsuid(1003), _ret == 0);
		CHECK(setuid(1000));
		CHECK_WITH(uids_match(1000, 1000, 1000, 1000), _ret);
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);
}
END_TEST()

FN_TEST(setuid_without_effective_cap_setuid)
{
	struct __user_cap_data_struct cap_data[2];

	CHECK(setresuid(1000, 0, 1001));
	CHECK_WITH(setfsuid(1003), _ret == 0);
	read_cap_data(cap_data);
	cap_data[0].effective &= ~(1U << CAP_SETUID);
	write_cap_data(cap_data);
	CHECK_WITH(uids_match(1000, 0, 1001, 1003), _ret);

	TEST(setuid(1002), EPERM, _ret == -1);
	TEST_RES(uids_match(1000, 0, 1001, 1003), _ret);

	// Matching only the effective UID does not authorize setuid.
	TEST(setuid(0), EPERM, _ret == -1);
	TEST_RES(uids_match(1000, 0, 1001, 1003), _ret);

	TEST_SUCC(setuid(1000));
	TEST_RES(uids_match(1000, 1000, 1001, 1000), _ret);

	// Reusing the real UID also resets FSUID when EUID stays the same.
	CHECK_WITH(setfsuid(1001), _ret == 1000);
	CHECK_WITH(uids_match(1000, 1000, 1001, 1001), _ret);
	TEST_SUCC(setuid(1000));
	TEST_RES(uids_match(1000, 1000, 1001, 1000), _ret);
	TEST_SUCC(setuid(1001));
	TEST_RES(uids_match(1000, 1001, 1001, 1001), _ret);
}
END_TEST()
