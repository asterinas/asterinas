/* SPDX-License-Identifier: MPL-2.0 */

#ifndef FS_REGRESSION_ENV_H
#define FS_REGRESSION_ENV_H

#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include "../../common/test.h"

/* Enter the directory prepared for this invocation before using relative paths. */
static inline void fs_enter_test_dir(void)
{
	const char *path = getenv("FS_TEST_DIR");

	CHECK_WITH((path != NULL && path[0] == '/'), _ret);
	CHECK(chdir(path));
}

/* Symlink targets must remain absolute when the test paths are relative. */
static inline void fs_absolute_test_path(char *buf, size_t size,
					 const char *path)
{
	const char *dir = getenv("FS_TEST_DIR");

	CHECK_WITH((dir != NULL && dir[0] == '/'), _ret);
	CHECK_WITH(snprintf(buf, size, "%s/%s", dir, path),
		   _ret > 0 && (size_t)_ret < size);
}

/* System tests use scratch when their fixture is independent of a data FS. */
static inline void fs_enter_scratch_dir(void)
{
	const char *path = getenv("FS_SCRATCH");

	CHECK_WITH((path != NULL && path[0] == '/'), _ret);
	CHECK(chdir(path));
}

#endif /* FS_REGRESSION_ENV_H */
