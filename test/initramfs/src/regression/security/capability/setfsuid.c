// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "setid.h"

FN_TEST(setfsuid_permissions)
{
	TEST_SUCC(setresuid(1000, 0, 1001));
	TEST_RES(setfsuid(1002), _ret == 0);
	TEST_RES(uids_match(1000, 0, 1001, 1002), _ret);

	drop_effective_capability(CAP_SETUID);

	TEST_RES(setfsuid(1002), _ret == 1002);
	TEST_RES(setfsuid(1003), _ret == 1002);
	TEST_RES(uids_match(1000, 0, 1001, 1002), _ret);

	TEST_RES(setfsuid(1000), _ret == 1002);
	TEST_RES(uids_match(1000, 0, 1001, 1000), _ret);
	TEST_RES(setfsuid(0), _ret == 1000);
	TEST_RES(uids_match(1000, 0, 1001, 0), _ret);
	TEST_RES(setfsuid(1001), _ret == 0);
	TEST_RES(uids_match(1000, 0, 1001, 1001), _ret);
}
END_TEST()
