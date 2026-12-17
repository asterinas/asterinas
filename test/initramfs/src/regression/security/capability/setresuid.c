// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <stdbool.h>
#include <sys/fsuid.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/capability.h"

static bool uids_match(uid_t real, uid_t effective, uid_t saved, uid_t fs)
{
	uid_t ruid, euid, suid;
	uid_t fsuid = setfsuid((uid_t)-1);

	CHECK(getresuid(&ruid, &euid, &suid));
	return ruid == real && euid == effective && suid == saved &&
	       fsuid == fs;
}

FN_TEST(setresuid_with_cap_setuid)
{
	int status;
	pid_t pid = CHECK(fork());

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
	struct __user_cap_data_struct cap_data[2];

	CHECK(setresuid(1000, 0, 1001));
	CHECK_WITH(setfsuid(1002), _ret == 0);
	read_cap_data(cap_data);
	cap_data[0].effective &= ~(1U << CAP_SETUID);
	write_cap_data(cap_data);
	CHECK_WITH(uids_match(1000, 0, 1001, 1002), _ret);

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

	CHECK_WITH(setfsuid(1000), _ret == 1001);
	CHECK_WITH(uids_match(1000, 1001, 1001, 1000), _ret);
	TEST_SUCC(setresuid(-1, -1, 1000));
	TEST_RES(uids_match(1000, 1001, 1000, 1001), _ret);
}
END_TEST()
