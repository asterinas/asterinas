// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_DIR "/tmp/ramfs_rmdir"

FN_TEST(rmdir_updates_ctime)
{
	struct stat st;
	time_t old_ctime;
	int fd;

	TEST_SUCC(mkdir(TEST_DIR, 0755));
	fd = TEST_SUCC(open(TEST_DIR, O_RDONLY | O_DIRECTORY));
	TEST_SUCC(fstat(fd, &st));
	old_ctime = st.st_ctime;
	sleep(1);
	TEST_SUCC(rmdir(TEST_DIR));
	TEST_RES(fstat(fd, &st), st.st_ctime > old_ctime);
	TEST_SUCC(close(fd));
}
END_TEST()
