// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_redirect_metacopy"

#include <sys/xattr.h>

#include "ovl_common.h"

#define REDIRECT_XATTR "trusted.overlay.redirect"
#define METACOPY_XATTR "trusted.overlay.metacopy"
#define LOWER_DATA "lower-data"

/* Returns 1 when `path` carries the extended attribute `name`, 0 otherwise. */
static int has_xattr(const char *path, const char *name)
{
	char value[64];
	ssize_t written = getxattr(path, name, value, sizeof(value));

	errno = 0;
	return written >= 0;
}

/* Returns 1 when `path`'s xattr `name` starts with `prefix`, 0 otherwise. */
static int xattr_starts_with(const char *path, const char *name,
			     const char *prefix)
{
	char value[64];
	size_t prefix_len = strlen(prefix);
	ssize_t written = getxattr(path, name, value, sizeof(value));

	errno = 0;
	if (written < 0 || (size_t)written < prefix_len)
		return 0;
	return memcmp(value, prefix, prefix_len) == 0;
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

static void setup_overlay_tree(void)
{
	create_overlay_dirs();

	/* A lower-backed directory moved to another parent needs a redirect. */
	create_dir(LOWER_DIR "/from");
	write_file(LOWER_DIR "/from/file", LOWER_DATA);
	create_dir(LOWER_DIR "/to");

	/* A metadata write on a lower file copies up only its metadata. */
	write_file(LOWER_DIR "/file", LOWER_DATA);

	/* A link of this lower file must publish a metadata-only upper with a redirect. */
	write_file(LOWER_DIR "/link_source", LOWER_DATA);
}

static void cleanup_overlay_tree(void)
{
	ASSERT_SUCC(remove_tree(UPPER_DIR));
	ASSERT_SUCC(remove_tree(WORK_DIR));
	ASSERT_SUCC(rmdir(MERGED_DIR));
	ASSERT_SUCC(remove_tree(LOWER_DIR));
	ASSERT_SUCC(rmdir(BASE_DIR));
}

FN_BEFORE_ALL(init)
{
	setup_overlay_tree();
	mount_overlay_with(",metacopy=on,redirect_dir=on");
}

FN_TEST(rename_keeps_lower_content)
{
	struct stat st;

	ASSERT_SUCC(rename(MERGED_DIR "/from", MERGED_DIR "/to/from"));
	ASSERT_RES(content_matches(MERGED_DIR "/to/from/file", LOWER_DATA),
		   _ret == 1);
	ASSERT_RES(has_xattr(UPPER_DIR "/to/from", REDIRECT_XATTR), _ret == 1);
	/* A directory copy-up publishes full data, never a metadata-only record. */
	ASSERT_RES(has_xattr(UPPER_DIR "/to/from", METACOPY_XATTR), _ret == 0);
	ASSERT_ERRNO(lstat(MERGED_DIR "/from", &st), ENOENT);
}

FN_TEST(chmod_keeps_lower_content)
{
	ASSERT_SUCC(chmod(MERGED_DIR "/file", 0600));
	ASSERT_RES(content_matches(MERGED_DIR "/file", LOWER_DATA), _ret == 1);
	ASSERT_RES(has_xattr(UPPER_DIR "/file", METACOPY_XATTR), _ret == 1);
}

FN_TEST(link_metadata_only_source)
{
	struct stat source_st;
	struct stat link_st;
	struct stat link2_st;
	int fd;

	ASSERT_SUCC(link(MERGED_DIR "/link_source",
			 MERGED_DIR "/to/link_source_link"));
	ASSERT_SUCC(stat(MERGED_DIR "/link_source", &source_st));
	ASSERT_SUCC(stat(MERGED_DIR "/to/link_source_link", &link_st));
	ASSERT_RES(source_st.st_dev == link_st.st_dev &&
			   source_st.st_ino == link_st.st_ino,
		   _ret == 1);
	ASSERT_RES(content_matches(MERGED_DIR "/link_source", LOWER_DATA),
		   _ret == 1);
	ASSERT_RES(content_matches(MERGED_DIR "/to/link_source_link",
				   LOWER_DATA),
		   _ret == 1);
	ASSERT_RES(has_xattr(UPPER_DIR "/link_source", METACOPY_XATTR),
		   _ret == 1);
	ASSERT_RES(xattr_starts_with(UPPER_DIR "/link_source", REDIRECT_XATTR,
				     "/"),
		   _ret == 1);

	/* A writable open completes the deferred data copy-up for both names. */
	ASSERT_SUCC(fd = open(MERGED_DIR "/to/link_source_link", O_WRONLY));
	ASSERT_SUCC(close(fd));
	ASSERT_RES(has_xattr(UPPER_DIR "/link_source", METACOPY_XATTR),
		   _ret == 0);
	ASSERT_RES(content_matches(MERGED_DIR "/link_source", LOWER_DATA),
		   _ret == 1);
	ASSERT_RES(content_matches(MERGED_DIR "/to/link_source_link",
				   LOWER_DATA),
		   _ret == 1);

	/* A later link of the now data-bearing source still shares one inode. */
	ASSERT_SUCC(link(MERGED_DIR "/link_source",
			 MERGED_DIR "/to/link_source_link2"));
	ASSERT_RES(content_matches(MERGED_DIR "/to/link_source_link2",
				   LOWER_DATA),
		   _ret == 1);
	ASSERT_SUCC(stat(MERGED_DIR "/link_source", &source_st));
	ASSERT_SUCC(stat(MERGED_DIR "/to/link_source_link2", &link2_st));
	ASSERT_RES(source_st.st_dev == link2_st.st_dev &&
			   source_st.st_ino == link2_st.st_ino,
		   _ret == 1);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	cleanup_overlay_tree();
}
