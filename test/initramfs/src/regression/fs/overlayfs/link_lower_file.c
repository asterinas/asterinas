// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_link_lower_file"

#include "ovl_common.h"

#define SOURCE_NAME "source"
#define TARGET_DIR_NAME "target"
#define LINK_NAME "link"

static void setup_overlay_tree(void)
{
	create_overlay_dirs();

	write_file(LOWER_DIR "/" SOURCE_NAME, "link-source-data");
	create_dir(UPPER_DIR "/" TARGET_DIR_NAME);
}

static void cleanup_overlay_tree(void)
{
	ASSERT_RES(unlink(UPPER_DIR "/" TARGET_DIR_NAME "/" LINK_NAME),
		   _ret == 0 || errno == ENOENT);
	ASSERT_SUCC(rmdir(UPPER_DIR "/" TARGET_DIR_NAME));
	ASSERT_RES(unlink(UPPER_DIR "/" SOURCE_NAME),
		   _ret == 0 || errno == ENOENT);
	ASSERT_SUCC(unlink(LOWER_DIR "/" SOURCE_NAME));

	remove_overlay_dirs();
	ASSERT_SUCC(rmdir(LOWER_DIR));
	ASSERT_SUCC(rmdir(BASE_DIR));
}

FN_BEFORE_ALL(init)
{
	setup_overlay_tree();
	mount_overlay();
}

FN_TEST(link_lower_file)
{
	struct stat st_source, st_link;

	ASSERT_SUCC(link(MERGED_DIR "/" SOURCE_NAME,
			 MERGED_DIR "/" TARGET_DIR_NAME "/" LINK_NAME));
	ASSERT_SUCC(stat(MERGED_DIR "/" SOURCE_NAME, &st_source));
	ASSERT_SUCC(
		stat(MERGED_DIR "/" TARGET_DIR_NAME "/" LINK_NAME, &st_link));
	ASSERT_RES(st_source.st_dev, _ret == st_link.st_dev);
	ASSERT_RES(st_source.st_ino, _ret == st_link.st_ino);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	cleanup_overlay_tree();
}
