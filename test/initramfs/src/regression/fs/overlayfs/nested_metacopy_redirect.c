// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_nested_metacopy"
#define LOWER_DIR BASE_DIR "/lower0"
#define L1_DIR BASE_DIR "/lower1"
#define L2_DIR BASE_DIR "/lower2"

#include <sys/xattr.h>

#include "ovl_common.h"

#define REDIRECT_XATTR "trusted.overlay.redirect"
#define METACOPY_XATTR "trusted.overlay.metacopy"

/*
 * A data scan that meets a metadata-only lower record must follow that
 * record's redirect. Layer 0 holds the record the lookup finds; layer 1 holds
 * a metadata-only record that names its data elsewhere; layer 2 holds both the
 * real data and a same-named decoy. The portable zero-length metacopy value is
 * the version-0 record, so the layers can be prepared without a staging mount.
 */
static int mount_nested_overlay(void)
{
	char options[512];

	snprintf(
		options, sizeof(options),
		"lowerdir=%s:%s:%s,upperdir=%s,workdir=%s,metacopy=on,redirect_dir=on",
		LOWER_DIR, L1_DIR, L2_DIR, UPPER_DIR, WORK_DIR);
	return mount("overlay", MERGED_DIR, "overlay", 0, options);
}

/* Returns 1 when `path` holds exactly `expected`, 0 otherwise. */
static int content_matches(const char *path, const char *expected)
{
	char buffer[64];
	ssize_t written;
	int fd = open(path, O_RDONLY);

	if (fd < 0) {
		errno = 0;
		return 0;
	}
	written = read(fd, buffer, sizeof(buffer) - 1);
	close(fd);
	errno = 0;
	if (written < 0)
		return 0;
	buffer[written] = '\0';
	return strcmp(buffer, expected) == 0;
}

/* Creates one metadata-only file, optionally naming its data by `redirect`. */
static void create_record(const char *path, const char *redirect)
{
	write_file(path, "");
	ASSERT_SUCC(setxattr(path, METACOPY_XATTR, "", 0, 0));
	if (redirect != NULL)
		ASSERT_SUCC(setxattr(path, REDIRECT_XATTR, redirect,
				     strlen(redirect), 0));
}

FN_BEFORE_ALL(init)
{
	create_overlay_dirs();
	create_dir(L1_DIR);
	create_dir(L2_DIR);
	create_dir(L1_DIR "/src");
	create_dir(L2_DIR "/src");

	/* The record the lookup finds, with no redirect of its own. */
	create_record(LOWER_DIR "/f", NULL);
	create_record(LOWER_DIR "/g", NULL);

	/* The nested records: one absolute redirect and one relative. */
	create_record(L1_DIR "/f", "/src/f");
	create_record(L1_DIR "/g", "g2");

	/* A decoy in the hit layer pins the absolute start to the layer below it. */
	write_file(L1_DIR "/src/f", "l1-wrong");

	/* The real data and the same-name decoys in the deepest layer. */
	write_file(L2_DIR "/src/f", "want");
	write_file(L2_DIR "/f", "wrong");
	write_file(L2_DIR "/g2", "rel-want");
	write_file(L2_DIR "/g", "rel-wrong");

	ASSERT_SUCC(mount_nested_overlay());
}

FN_TEST(nested_metacopy_redirect)
{
	ASSERT_RES(content_matches(MERGED_DIR "/f", "want"), _ret == 1);
	ASSERT_RES(content_matches(MERGED_DIR "/g", "rel-want"), _ret == 1);

	/* A remount must reach the same data: the scan is not a cache artifact. */
	ASSERT_SUCC(umount(MERGED_DIR));
	ASSERT_SUCC(mount_nested_overlay());
	ASSERT_RES(content_matches(MERGED_DIR "/f", "want"), _ret == 1);
	ASSERT_RES(content_matches(MERGED_DIR "/g", "rel-want"), _ret == 1);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	remove_overlay_dirs();
	ASSERT_SUCC(remove_tree(L1_DIR));
	ASSERT_SUCC(remove_tree(L2_DIR));
	ASSERT_SUCC(remove_tree(LOWER_DIR));
	ASSERT_SUCC(rmdir(BASE_DIR));
}
