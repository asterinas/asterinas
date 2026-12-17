// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <stdbool.h>
#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/capability.h"

static bool gids_match(gid_t real, gid_t effective, gid_t saved, gid_t fs)
{
	gid_t rgid, egid, sgid;
	gid_t fsgid = setfsgid((gid_t)-1);

	CHECK(getresgid(&rgid, &egid, &sgid));
	return rgid == real && egid == effective && sgid == saved &&
	       fsgid == fs;
}

FN_TEST(setresgid_permissions)
{
	struct __user_cap_data_struct cap_data[2];

	TEST_SUCC(setresgid(711, 712, 713));
	TEST_RES(gids_match(711, 712, 713, 712), _ret);
	CHECK_WITH(setfsgid(714), _ret == 712);
	read_cap_data(cap_data);
	cap_data[0].effective &= ~(1U << CAP_SETGID);
	write_cap_data(cap_data);
	CHECK_WITH(gids_match(711, 712, 713, 714), _ret);

	TEST(setresgid(715, 711, 712), EPERM, _ret == -1);
	TEST_RES(gids_match(711, 712, 713, 714), _ret);
	TEST(setresgid(713, 715, 712), EPERM, _ret == -1);
	TEST_RES(gids_match(711, 712, 713, 714), _ret);
	TEST(setresgid(713, 711, 715), EPERM, _ret == -1);
	TEST_RES(gids_match(711, 712, 713, 714), _ret);

	TEST_SUCC(setresgid(713, 711, 712));
	TEST_RES(gids_match(713, 711, 712, 711), _ret);
	TEST_SUCC(setresgid(-1, 713, -1));
	TEST_RES(gids_match(713, 713, 712, 713), _ret);
	TEST_SUCC(setresgid(712, -1, 713));
	TEST_RES(gids_match(712, 713, 713, 713), _ret);

	CHECK_WITH(setfsgid(712), _ret == 713);
	CHECK_WITH(gids_match(712, 713, 713, 712), _ret);
	TEST_SUCC(setresgid(-1, -1, 712));
	TEST_RES(gids_match(712, 713, 712, 713), _ret);
}
END_TEST()
