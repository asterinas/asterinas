// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_lchown_lower_symlink"

#include "ovl_common.h"

#define LINK_NAME "link"
#define LINK_TARGET "lower-symlink-target"
#define NEW_UID 1234
#define NEW_GID 1234

static void setup_overlay_tree(void)
{
	create_overlay_dirs();

	ASSERT_SUCC(symlink(LINK_TARGET, LOWER_DIR "/" LINK_NAME));
}

static void cleanup_overlay_tree(void)
{
	ASSERT_RES(unlink(UPPER_DIR "/" LINK_NAME),
		   _ret == 0 || errno == ENOENT);
	ASSERT_SUCC(unlink(LOWER_DIR "/" LINK_NAME));

	remove_overlay_dirs();
	ASSERT_SUCC(rmdir(LOWER_DIR));
	ASSERT_SUCC(rmdir(BASE_DIR));
}

FN_BEFORE_ALL(init)
{
	setup_overlay_tree();
	mount_overlay();
}

FN_TEST(lchown_lower_symlink)
{
	char target[64] = { 0 };
	struct stat st;

	ASSERT_SUCC(lchown(MERGED_DIR "/" LINK_NAME, NEW_UID, NEW_GID));
	ASSERT_SUCC(lstat(MERGED_DIR "/" LINK_NAME, &st));
	ASSERT_RES(st.st_uid, _ret == NEW_UID);
	ASSERT_RES(st.st_gid, _ret == NEW_GID);
	ASSERT_RES(readlink(MERGED_DIR "/" LINK_NAME, target, sizeof(target)),
		   _ret == (ssize_t)strlen(LINK_TARGET));
	ASSERT_RES(strcmp(target, LINK_TARGET), _ret == 0);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	cleanup_overlay_tree();
}
