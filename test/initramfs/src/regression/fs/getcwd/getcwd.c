// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <limits.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"

#define PARENT_MOUNT "/tmp/getcwd_parent"
#define CHILD_MOUNT "/tmp/getcwd_parent/child"
#define CWD_PATH "/tmp/getcwd_parent/child/cwd"
#define UNREACHABLE_PREFIX "(unreachable)"

static void ensure_dir(const char *path)
{
	ASSERT(mkdir(path, 0755) == 0 || errno == EEXIST);
}

FN_TEST(getcwd_small_buffer_returns_erange)
{
	char small[1];
	errno = 0;
	ASSERT(getcwd(small, 1) == NULL && errno == ERANGE);
}

FN_TEST(getcwd_after_detaching_parent_with_child)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(PARENT_MOUNT);
	ASSERT_SUCC(mount("none", PARENT_MOUNT, "tmpfs", 0, NULL));
	ensure_dir(CHILD_MOUNT);
	ASSERT_SUCC(mount("none", CHILD_MOUNT, "tmpfs", 0, NULL));
	ensure_dir(CWD_PATH);
	ASSERT_SUCC(chdir(CWD_PATH));

	ASSERT_SUCC(umount2(PARENT_MOUNT, MNT_DETACH));

	char cwd[PATH_MAX];
	ASSERT_RES(syscall(SYS_getcwd, cwd, sizeof(cwd)),
		   strncmp(cwd, UNREACHABLE_PREFIX,
			   strlen(UNREACHABLE_PREFIX)) == 0);

	ASSERT_SUCC(chdir("/"));
	ASSERT_SUCC(rmdir(PARENT_MOUNT));
}
