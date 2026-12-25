// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/rename_test"
#define DIR BASE_DIR "/dir"
#define DIR_RENAMED BASE_DIR "/dir_renamed"
#define DIR_CHILD DIR "/child"
#define DIR_GRANDCHILD DIR_CHILD "/grandchild"
#define DIR_TARGET DIR_GRANDCHILD "/moved"

#define DIR_RENAMED_CHILD DIR_RENAMED "/child"
#define DIR_RENAMED_GRANDCHILD DIR_RENAMED_CHILD "/grandchild"
#define FILE_A BASE_DIR "/A"
#define FILE_B BASE_DIR "/B"

#define CROSS_MOUNT_DIR BASE_DIR "/mnt"
#define CROSS_MOUNT_DIR_CHILD CROSS_MOUNT_DIR "/child"

FN_BEFORE_ALL(prepare_base_dir)
{
	ASSERT_SUCC(isolate_mount_namespace());
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
}

#define PREPARE_TREE()                                    \
	do {                                              \
		ASSERT_SUCC(mkdir(DIR, 0755));            \
		ASSERT_SUCC(mkdir(DIR_CHILD, 0755));      \
		ASSERT_SUCC(mkdir(DIR_GRANDCHILD, 0755)); \
	} while (0)

#define REMOVE_TREE(root, child, grandchild)    \
	do {                                    \
		ASSERT_SUCC(rmdir(grandchild)); \
		ASSERT_SUCC(rmdir(child));      \
		ASSERT_SUCC(rmdir(root));       \
	} while (0)

FN_TEST(rename_into_descendant)
{
	PREPARE_TREE();

	ASSERT_ERRNO(rename(DIR, DIR_TARGET), EINVAL);
	ASSERT_SUCC(access(DIR, F_OK));
	ASSERT_SUCC(access(DIR_GRANDCHILD, F_OK));

	REMOVE_TREE(DIR, DIR_CHILD, DIR_GRANDCHILD);
}

FN_TEST(rename_to_self)
{
	PREPARE_TREE();

	ASSERT_SUCC(rename(DIR, DIR));
	ASSERT_SUCC(access(DIR, F_OK));
	ASSERT_SUCC(access(DIR_GRANDCHILD, F_OK));

	REMOVE_TREE(DIR, DIR_CHILD, DIR_GRANDCHILD);
}

FN_TEST(rename_to_new_name)
{
	PREPARE_TREE();

	ASSERT_SUCC(rename(DIR, DIR_RENAMED));
	ASSERT_SUCC(access(DIR_RENAMED, F_OK));
	ASSERT_SUCC(access(DIR_RENAMED_CHILD, F_OK));
	ASSERT_ERRNO(access(DIR, F_OK), ENOENT);

	REMOVE_TREE(DIR_RENAMED, DIR_RENAMED_CHILD, DIR_RENAMED_GRANDCHILD);
}

FN_TEST(rename_overwrites_negative_cache_on_ext2)
{
	int fd_a = ASSERT_SUCC(open(FILE_A, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd_a));
	int fd_b = ASSERT_SUCC(open(FILE_B, O_CREAT | O_WRONLY, 0644));
	ASSERT_SUCC(close(fd_b));

	ASSERT_SUCC(unlink(FILE_B));
	ASSERT_ERRNO(access(FILE_B, F_OK), ENOENT);

	ASSERT_SUCC(rename(FILE_A, FILE_B));
	ASSERT_SUCC(access(FILE_B, F_OK));
	ASSERT_SUCC(access(FILE_B, F_OK));

	ASSERT_SUCC(unlink(FILE_B));
}

// On Linux, `renameat2` checks for mountpoint crossing before
// checking whether the new path is inside the old directory.
FN_TEST(rename_errno_order)
{
	PREPARE_TREE();
	ASSERT_SUCC(mkdir(CROSS_MOUNT_DIR, 0755));
	ASSERT_SUCC(mount("tmpfs", CROSS_MOUNT_DIR, "tmpfs", 0, NULL));
	ASSERT_SUCC(mkdir(CROSS_MOUNT_DIR_CHILD, 0755));

	errno = 0;
	int result = rename(DIR, CROSS_MOUNT_DIR_CHILD);
	int error = errno;
	int source = access(DIR, F_OK);
	int target = access(CROSS_MOUNT_DIR_CHILD, F_OK);

	ASSERT_SUCC(rmdir(CROSS_MOUNT_DIR_CHILD));
	ASSERT_SUCC(umount(CROSS_MOUNT_DIR));
	ASSERT_SUCC(rmdir(CROSS_MOUNT_DIR));
	REMOVE_TREE(DIR, DIR_CHILD, DIR_GRANDCHILD);

	ASSERT(result == -1 && error == EXDEV);
	ASSERT(source == 0 && target == 0);
}

FN_TEST(rename_dir_replace_nlink)
{
	const char *src_parent = BASE_DIR "/src_parent";
	const char *src_child = BASE_DIR "/src_parent/child";
	const char *dst_parent = BASE_DIR "/dst_parent";
	const char *dst_child = BASE_DIR "/dst_parent/child";

	ASSERT_SUCC(mkdir(src_parent, 0755));
	ASSERT_SUCC(mkdir(src_child, 0755));
	ASSERT_SUCC(mkdir(dst_parent, 0755));
	ASSERT_SUCC(mkdir(dst_child, 0755));

	struct stat st_before;
	ASSERT_SUCC(stat(dst_parent, &st_before));

	ASSERT_SUCC(rename(src_child, dst_child));

	struct stat st_after;
	ASSERT_RES(stat(dst_parent, &st_after),
		   st_after.st_nlink == st_before.st_nlink);

	ASSERT_SUCC(rmdir(dst_child));
	ASSERT_SUCC(rmdir(dst_parent));
	ASSERT_SUCC(rmdir(src_parent));
}

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
