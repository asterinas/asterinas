/* SPDX-License-Identifier: MPL-2.0 */
#define _GNU_SOURCE

#include "../../common/env.h"
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#define CROSS_LINK_NAME "cross_mount_tmpfile"

FN_SETUP(prepare)
{
	fs_enter_test_dir();
}
END_SETUP()

FN_TEST(tmpfile_linkat_cross_mount_returns_exdev)
{
	const char *aux = getenv("FS_AUX_DIR");
	struct stat source_stat, target_stat;

	CHECK_WITH((aux != NULL && aux[0] == '/'), _ret);
	CHECK(stat(".", &source_stat));
	CHECK(stat(aux, &target_stat));
	CHECK_WITH((source_stat.st_dev != target_stat.st_dev), _ret);

	int fd = CHECK(open(".", O_TMPFILE | O_RDWR, 0666));
	int target_fd = CHECK(open(aux, O_RDONLY | O_DIRECTORY));

	TEST_ERRNO(linkat(fd, "", target_fd, CROSS_LINK_NAME, AT_EMPTY_PATH),
		   EXDEV);
	CHECK(close(target_fd));
	CHECK(close(fd));
}
END_TEST()
