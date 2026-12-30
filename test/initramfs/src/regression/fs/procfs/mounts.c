// SPDX-License-Identifier: MPL-2.0

#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(mounts_symlink_size)
{
	const char expected_target[] = "self/mounts";
	const off_t expected_size = sizeof(expected_target) - 1;
	struct stat st;
	char buf[32];

	ASSERT_RES(lstat("/proc/mounts", &st),
		   _ret == 0 && S_ISLNK(st.st_mode) &&
			   st.st_size == expected_size);
	ASSERT_RES(readlink("/proc/mounts", buf, sizeof(buf)),
		   _ret == expected_size &&
			   memcmp(buf, expected_target, expected_size) == 0);
}
