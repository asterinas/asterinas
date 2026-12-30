// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "setid.h"

FN_TEST(setresgid_permissions)
{
	TEST_SUCC(setresgid(711, 712, 713));
	TEST_RES(gids_match(711, 712, 713, 712), _ret);
	TEST_RES(setfsgid(714), _ret == 712);
	drop_effective_capability(CAP_SETGID);
	TEST_RES(gids_match(711, 712, 713, 714), _ret);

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

	TEST_RES(setfsgid(712), _ret == 713);
	TEST_RES(gids_match(712, 713, 713, 712), _ret);
	TEST_SUCC(setresgid(-1, -1, 712));
	TEST_RES(gids_match(712, 713, 712, 713), _ret);
}
END_TEST()
