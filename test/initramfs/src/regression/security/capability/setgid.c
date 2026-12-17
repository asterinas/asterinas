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

FN_TEST(setgid_permissions)
{
	struct __user_cap_data_struct cap_data[2];

	TEST_SUCC(setgid(1004));
	TEST_RES(gids_match(1004, 1004, 1004, 1004), _ret);

	CHECK(setresgid(1000, 1001, 1002));
	CHECK_WITH(setfsgid(1003), _ret == 1001);
	read_cap_data(cap_data);
	cap_data[0].effective &= ~(1U << CAP_SETGID);
	write_cap_data(cap_data);
	CHECK_WITH(gids_match(1000, 1001, 1002, 1003), _ret);

	TEST(setgid(1004), EPERM, _ret == -1);
	TEST_RES(gids_match(1000, 1001, 1002, 1003), _ret);
	TEST(setgid(1003), EPERM, _ret == -1);
	TEST_RES(gids_match(1000, 1001, 1002, 1003), _ret);

	TEST_SUCC(setgid(1000));
	TEST_RES(gids_match(1000, 1000, 1002, 1000), _ret);
	TEST_SUCC(setgid(1002));
	TEST_RES(gids_match(1000, 1002, 1002, 1002), _ret);

	// Reusing the saved GID also resets FSGID when EGID stays the same.
	CHECK_WITH(setfsgid(1000), _ret == 1002);
	CHECK_WITH(gids_match(1000, 1002, 1002, 1000), _ret);
	TEST_SUCC(setgid(1002));
	TEST_RES(gids_match(1000, 1002, 1002, 1002), _ret);
}
END_TEST()
