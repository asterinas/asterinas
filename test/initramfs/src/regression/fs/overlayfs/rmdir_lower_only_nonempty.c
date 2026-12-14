// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_rmdir_lower_only"

#include "ovl_common.h"

static void setup_overlay_tree(void)
{
	create_overlay_dirs();

	create_dir(LOWER_DIR "/target");
	write_file(LOWER_DIR "/target/.wh.foo", "data");
}

static void cleanup_overlay_tree(void)
{
	ASSERT_SUCC(unlink(LOWER_DIR "/target/.wh.foo"));
	ASSERT_SUCC(rmdir(LOWER_DIR "/target"));

	remove_overlay_dirs();
	ASSERT_SUCC(rmdir(LOWER_DIR));
	ASSERT_SUCC(rmdir(BASE_DIR));
}

FN_BEFORE_ALL(init)
{
	setup_overlay_tree();
	mount_overlay();
}

FN_TEST(rmdir_lower_only_nonempty)
{
	ASSERT_ERRNO(rmdir(MERGED_DIR "/target"), ENOTEMPTY);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	cleanup_overlay_tree();
}
