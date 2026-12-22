// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define BASE_DIR "/ext2/rename_test"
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

static void ensure_dir(const char *path)
{
	ASSERT(mkdir(path, 0755) >= 0 || errno == EEXIST);
}

static void remove_if_exists(const char *path)
{
	ASSERT(rmdir(path) == 0 || errno == ENOENT);
}

static void ensure_test_tree(void)
{
	ensure_dir(BASE_DIR);
	ensure_dir(DIR);
	ensure_dir(DIR_CHILD);
	ensure_dir(DIR_GRANDCHILD);
	ensure_dir(CROSS_MOUNT_DIR);
}

static void cleanup_test_tree(void)
{
	ASSERT(unlink(FILE_A) == 0 || errno == ENOENT);
	ASSERT(unlink(FILE_B) == 0 || errno == ENOENT);
	remove_if_exists(DIR_TARGET);
	remove_if_exists(DIR_RENAMED_GRANDCHILD);
	remove_if_exists(DIR_RENAMED_CHILD);
	remove_if_exists(DIR_GRANDCHILD);
	remove_if_exists(CROSS_MOUNT_DIR_CHILD);
	remove_if_exists(DIR_RENAMED);
	remove_if_exists(CROSS_MOUNT_DIR);
	remove_if_exists(DIR_CHILD);
	remove_if_exists(DIR);
	remove_if_exists(BASE_DIR);
}

FN_BEFORE_ALL(cleanup_before_test)
{
	cleanup_test_tree();
}

FN_TEST(rename_into_descendant)
{
	ensure_test_tree();

	ASSERT_ERRNO(rename(DIR, DIR_TARGET), EINVAL);
	ASSERT_SUCC(access(DIR, F_OK));
	ASSERT_SUCC(access(DIR_GRANDCHILD, F_OK));

	cleanup_test_tree();
}

FN_TEST(rename_to_self)
{
	ensure_test_tree();

	ASSERT_SUCC(rename(DIR, DIR));
	ASSERT_SUCC(access(DIR, F_OK));
	ASSERT_SUCC(access(DIR_GRANDCHILD, F_OK));

	cleanup_test_tree();
}

FN_TEST(rename_to_new_name)
{
	ensure_test_tree();

	ASSERT_SUCC(rename(DIR, DIR_RENAMED));
	ASSERT_SUCC(access(DIR_RENAMED, F_OK));
	ASSERT_SUCC(access(DIR_RENAMED_CHILD, F_OK));
	ASSERT_ERRNO(access(DIR, F_OK), ENOENT);

	cleanup_test_tree();
}

FN_TEST(rename_overwrites_negative_cache_on_ext2)
{
	ensure_dir(BASE_DIR);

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
	cleanup_test_tree();
}

// On Linux, `renameat2` checks for mountpoint crossing before
// checking whether the new path is inside the old directory.
FN_TEST(rename_errno_order)
{
	ensure_test_tree();
	ASSERT_SUCC(mount("tmpfs", CROSS_MOUNT_DIR, "tmpfs", 0, NULL));
	ensure_dir(CROSS_MOUNT_DIR_CHILD);

	int result = rename(DIR, CROSS_MOUNT_DIR_CHILD);
	int error = errno;
	int source = access(DIR, F_OK);
	int target = access(CROSS_MOUNT_DIR_CHILD, F_OK);
	ASSERT_SUCC(umount(CROSS_MOUNT_DIR));

	ASSERT(result == -1 && error == EXDEV);
	ASSERT(source == 0 && target == 0);
	cleanup_test_tree();
}

FN_TEST(rename_dir_replace_nlink)
{
	const char *src_parent = BASE_DIR "/src_parent";
	const char *src_child = BASE_DIR "/src_parent/child";
	const char *dst_parent = BASE_DIR "/dst_parent";
	const char *dst_child = BASE_DIR "/dst_parent/child";

	ensure_dir(BASE_DIR);
	ensure_dir(src_parent);
	ensure_dir(src_child);
	ensure_dir(dst_parent);
	ensure_dir(dst_child);

	struct stat st_before;
	ASSERT_SUCC(stat(dst_parent, &st_before));

	ASSERT_SUCC(rename(src_child, dst_child));

	struct stat st_after;
	ASSERT_SUCC(stat(dst_parent, &st_after));
	ASSERT_RES(stat(dst_parent, &st_after),
		   st_after.st_nlink == st_before.st_nlink);

	remove_if_exists(dst_child);
	remove_if_exists(dst_parent);
	remove_if_exists(src_parent);
	remove_if_exists(BASE_DIR);
}
