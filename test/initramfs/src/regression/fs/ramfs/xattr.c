// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/tmp/ramfs_xattr"

FN_SETUP(init)
{
	int fd = CHECK(creat(TEST_FILE, 0644));
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(xattr_changes_update_ctime)
{
	struct stat st;
	time_t old_ctime;

	TEST_SUCC(stat(TEST_FILE, &st));
	old_ctime = st.st_ctime;
	sleep(1);
	TEST_SUCC(setxattr(TEST_FILE, "user.test", "value", 5, 0));
	TEST_RES(stat(TEST_FILE, &st), st.st_ctime > old_ctime);

	old_ctime = st.st_ctime;
	sleep(1);
	TEST_SUCC(removexattr(TEST_FILE, "user.test"));
	TEST_RES(stat(TEST_FILE, &st), st.st_ctime > old_ctime);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(TEST_FILE));
}
END_SETUP()
