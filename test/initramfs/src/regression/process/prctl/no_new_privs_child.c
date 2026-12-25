// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/test.h"
#include <linux/prctl.h>
#include <sys/auxv.h>
#include <sys/prctl.h>
#include <unistd.h>

#define NOBODY_UID 65534

FN_TEST(check_exec_state)
{
	int no_new_privs;
	uid_t uid;

	no_new_privs = ASSERT_SUCC(prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0));

	if (no_new_privs) {
		uid = getuid();
		ASSERT(geteuid() == uid);
		errno = 0;
		ASSERT(getauxval(AT_SECURE) == 0 && errno == 0);
		return;
	}

	ASSERT(getuid() == NOBODY_UID);
	ASSERT(geteuid() == 0);
	errno = 0;
	ASSERT(getauxval(AT_SECURE) == 1 && errno == 0);
}
