// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"

#define MOVE_ROOT "/tmp/move_mount_root"
#define MOVE_CHILD "/tmp/move_mount_root/child"
#define MOVE_TARGET "/tmp/move_mount_root/child/target"

static void ensure_dir(const char *path)
{
	ASSERT(mkdir(path, 0755) >= 0 || errno == EEXIST);
}

FN_TEST(move_mount_rejects_descendant_target)
{
	ASSERT_SUCC(isolate_mount_namespace());

	ensure_dir(MOVE_ROOT);
	ASSERT_SUCC(mount("tmpfs", MOVE_ROOT, "tmpfs", 0, NULL));

	ensure_dir(MOVE_CHILD);
	ASSERT_SUCC(mount("tmpfs", MOVE_CHILD, "tmpfs", 0, NULL));

	ensure_dir(MOVE_TARGET);

	ASSERT_ERRNO(mount(MOVE_ROOT, MOVE_ROOT, NULL, MS_MOVE, NULL), ELOOP);
	ASSERT_ERRNO(mount(MOVE_ROOT, MOVE_CHILD, NULL, MS_MOVE, NULL), ELOOP);
	ASSERT_ERRNO(mount(MOVE_ROOT, MOVE_TARGET, NULL, MS_MOVE, NULL), ELOOP);

	ASSERT_SUCC(umount(MOVE_CHILD));
	ASSERT_SUCC(umount(MOVE_ROOT));
}
