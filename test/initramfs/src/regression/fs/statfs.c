// SPDX-License-Identifier: MPL-2.0

/*
 * Regression test: statfs(2) and fstatfs(2) must always report ST_VALID
 * (0x20) in the f_flags field. Linux sets this bit unconditionally in
 * calculate_f_flags() to indicate that the kernel filled in f_flags.
 */

#define _GNU_SOURCE

#include <fcntl.h>
#include <string.h>
#include <sys/vfs.h>
#include <unistd.h>

#include "../common/test.h"

#define ST_VALID_BIT 0x20UL

FN_TEST(statfs_always_sets_st_valid)
{
	const char *paths[] = { "/", ".", NULL };

	for (int i = 0; paths[i] != NULL; i++) {
		struct statfs st;

		memset(&st, 0, sizeof(st));
		TEST_SUCC(statfs(paths[i], &st));

		/* ST_VALID must be present even when no mount flag is set. */
		TEST_RES(st.f_flags & ST_VALID_BIT, _ret == ST_VALID_BIT);
	}
}
END_TEST()

FN_TEST(fstatfs_always_sets_st_valid)
{
	struct statfs st_path;
	struct statfs st_fd;

	int fd = TEST_SUCC(open("/", O_RDONLY | O_DIRECTORY));

	memset(&st_path, 0, sizeof(st_path));
	memset(&st_fd, 0, sizeof(st_fd));

	TEST_SUCC(statfs("/", &st_path));
	TEST_SUCC(fstatfs(fd, &st_fd));

	/* fstatfs shares the same helper and must report ST_VALID too. */
	TEST_RES(st_fd.f_flags & ST_VALID_BIT, _ret == ST_VALID_BIT);

	/* Both entry points must agree on the whole f_flags field. */
	TEST_RES(st_fd.f_flags, _ret == st_path.f_flags);

	TEST_SUCC(close(fd));
}
END_TEST()
