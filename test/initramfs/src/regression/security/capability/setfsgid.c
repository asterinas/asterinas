// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <stdbool.h>
#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/capability.h"

static bool gids_match(gid_t real, gid_t effective, gid_t saved, gid_t fs)
{
	gid_t rgid, egid, sgid;

	CHECK(getresgid(&rgid, &egid, &sgid));
	return (gid_t)setfsgid((gid_t)-1) == fs && rgid == real &&
	       egid == effective && sgid == saved;
}

FN_TEST(setfsgid_permissions)
{
	struct __user_cap_data_struct cap_data[2];

	CHECK(setresgid(711, 712, 713));
	CHECK_WITH(setfsgid(714), _ret == 712);
	TEST_RES(setfsgid(715), _ret == 714);
	TEST_RES(gids_match(711, 712, 713, 715), _ret);

	read_cap_data(cap_data);
	cap_data[0].effective &= ~(1U << CAP_SETGID);
	write_cap_data(cap_data);

	TEST_RES(setfsgid(715), _ret == 715);
	TEST_RES(setfsgid(716), _ret == 715);
	TEST_RES(gids_match(711, 712, 713, 715), _ret);

	TEST_RES(setfsgid(711), _ret == 715);
	TEST_RES(gids_match(711, 712, 713, 711), _ret);
	TEST_RES(setfsgid(712), _ret == 711);
	TEST_RES(gids_match(711, 712, 713, 712), _ret);
	TEST_RES(setfsgid(713), _ret == 712);
	TEST_RES(gids_match(711, 712, 713, 713), _ret);
}
END_TEST()
