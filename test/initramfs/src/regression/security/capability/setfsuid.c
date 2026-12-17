// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <stdbool.h>
#include <sys/fsuid.h>
#include <unistd.h>

#include "../../common/capability.h"

static bool uids_match(uid_t real, uid_t effective, uid_t saved, uid_t fs)
{
	uid_t ruid, euid, suid;

	CHECK(getresuid(&ruid, &euid, &suid));
	return (uid_t)setfsuid((uid_t)-1) == fs && ruid == real &&
	       euid == effective && suid == saved;
}

FN_TEST(setfsuid_permissions)
{
	struct __user_cap_data_struct cap_data[2];

	CHECK(setresuid(1000, 0, 1001));
	TEST_RES(setfsuid(1002), _ret == 0);
	TEST_RES(uids_match(1000, 0, 1001, 1002), _ret);

	read_cap_data(cap_data);
	cap_data[0].effective &= ~(1U << CAP_SETUID);
	write_cap_data(cap_data);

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
