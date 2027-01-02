// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "setid.h"

FN_TEST(setregid_permissions)
{
	TEST_SUCC(setregid(715, 716));
	TEST_RES(gids_match(715, 716, 716, 716), _ret);

	TEST_SUCC(setresgid(711, 712, 713));
	TEST_RES(setfsgid(714), _ret == 712);
	drop_effective_capability(CAP_SETGID);
	TEST_RES(gids_match(711, 712, 713, 714), _ret);

	TEST(setregid(713, -1), EPERM, _ret == -1);
	TEST_RES(gids_match(711, 712, 713, 714), _ret);
	TEST(setregid(712, 715), EPERM, _ret == -1);
	TEST_RES(gids_match(711, 712, 713, 714), _ret);

	TEST_SUCC(setregid(-1, -1));
	TEST_RES(gids_match(711, 712, 713, 712), _ret);
	TEST_SUCC(setregid(-1, 713));
	TEST_RES(gids_match(711, 713, 713, 713), _ret);
	TEST_SUCC(setregid(-1, 711));
	TEST_RES(gids_match(711, 711, 713, 711), _ret);
	TEST_SUCC(setregid(711, -1));
	TEST_RES(gids_match(711, 711, 711, 711), _ret);
}
END_TEST()
