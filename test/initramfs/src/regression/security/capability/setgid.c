// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "setid.h"

FN_TEST(setgid_permissions)
{
	TEST_SUCC(setgid(1004));
	TEST_RES(gids_match(1004, 1004, 1004, 1004), _ret);

	TEST_SUCC(setresgid(1000, 1001, 1002));
	TEST_RES(setfsgid(1003), _ret == 1001);
	drop_effective_capability(CAP_SETGID);
	TEST_RES(gids_match(1000, 1001, 1002, 1003), _ret);

	TEST(setgid(1004), EPERM, _ret == -1);
	TEST_RES(gids_match(1000, 1001, 1002, 1003), _ret);
	TEST(setgid(1003), EPERM, _ret == -1);
	TEST_RES(gids_match(1000, 1001, 1002, 1003), _ret);

	// Matching only the effective GID does not authorize setgid.
	TEST(setgid(1001), EPERM, _ret == -1);
	TEST_RES(gids_match(1000, 1001, 1002, 1003), _ret);

	TEST_SUCC(setgid(1000));
	TEST_RES(gids_match(1000, 1000, 1002, 1000), _ret);
	TEST_SUCC(setgid(1002));
	TEST_RES(gids_match(1000, 1002, 1002, 1002), _ret);

	// Reusing the saved GID also resets FSGID when EGID stays the same.
	TEST_RES(setfsgid(1000), _ret == 1002);
	TEST_RES(gids_match(1000, 1002, 1002, 1000), _ret);
	TEST_SUCC(setgid(1002));
	TEST_RES(gids_match(1000, 1002, 1002, 1002), _ret);
}
END_TEST()
