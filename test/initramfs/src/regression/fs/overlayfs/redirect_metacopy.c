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
	CHECK(remove_tree(UPPER_DIR));
	CHECK(remove_tree(WORK_DIR));
	CHECK(rmdir(MERGED_DIR));
	CHECK(remove_tree(LOWER_DIR));
	CHECK(rmdir(BASE_DIR));
}

FN_SETUP(init)
{
	setup_overlay_tree();
	mount_overlay_with(",metacopy=on,redirect_dir=on");
}

END_SETUP()

FN_TEST(rename_keeps_lower_content)
{
	struct stat st;

	TEST_SUCC(rename(MERGED_DIR "/from", MERGED_DIR "/to/from"));
	TEST_RES(content_matches(MERGED_DIR "/to/from/file", LOWER_DATA),
		 _ret == 1);
	TEST_RES(has_xattr(UPPER_DIR "/to/from", REDIRECT_XATTR), _ret == 1);
	/* A directory copy-up publishes full data, never a metadata-only record. */
	TEST_RES(has_xattr(UPPER_DIR "/to/from", METACOPY_XATTR), _ret == 0);
	TEST_ERRNO(lstat(MERGED_DIR "/from", &st), ENOENT);
}

END_TEST()

FN_TEST(chmod_keeps_lower_content)
{
	TEST_SUCC(chmod(MERGED_DIR "/file", 0600));
	TEST_RES(content_matches(MERGED_DIR "/file", LOWER_DATA), _ret == 1);
	TEST_RES(has_xattr(UPPER_DIR "/file", METACOPY_XATTR), _ret == 1);
}

END_TEST()

FN_TEST(link_metadata_only_source)
{
	struct stat source_st;
	struct stat link_st;
	struct stat link2_st;
	int fd;

	TEST_SUCC(link(MERGED_DIR "/link_source",
		       MERGED_DIR "/to/link_source_link"));
	TEST_SUCC(stat(MERGED_DIR "/link_source", &source_st));
	TEST_SUCC(stat(MERGED_DIR "/to/link_source_link", &link_st));
	TEST_RES(source_st.st_dev == link_st.st_dev &&
			 source_st.st_ino == link_st.st_ino,
		 _ret == 1);
	TEST_RES(content_matches(MERGED_DIR "/link_source", LOWER_DATA),
		 _ret == 1);
	TEST_RES(content_matches(MERGED_DIR "/to/link_source_link", LOWER_DATA),
		 _ret == 1);
	TEST_RES(has_xattr(UPPER_DIR "/link_source", METACOPY_XATTR),
		 _ret == 1);
	TEST_RES(xattr_starts_with(UPPER_DIR "/link_source", REDIRECT_XATTR,
				   "/"),
		 _ret == 1);

	/* A writable open completes the deferred data copy-up for both names. */
	TEST_SUCC(fd = open(MERGED_DIR "/to/link_source_link", O_WRONLY));
	TEST_SUCC(close(fd));
	TEST_RES(has_xattr(UPPER_DIR "/link_source", METACOPY_XATTR),
		 _ret == 0);
	TEST_RES(content_matches(MERGED_DIR "/link_source", LOWER_DATA),
		 _ret == 1);
	TEST_RES(content_matches(MERGED_DIR "/to/link_source_link", LOWER_DATA),
		 _ret == 1);

	/* A later link of the now data-bearing source still shares one inode. */
	TEST_SUCC(link(MERGED_DIR "/link_source",
		       MERGED_DIR "/to/link_source_link2"));
	TEST_RES(content_matches(MERGED_DIR "/to/link_source_link2",
				 LOWER_DATA),
		 _ret == 1);
	TEST_SUCC(stat(MERGED_DIR "/link_source", &source_st));
	TEST_SUCC(stat(MERGED_DIR "/to/link_source_link2", &link2_st));
	TEST_RES(source_st.st_dev == link2_st.st_dev &&
			 source_st.st_ino == link2_st.st_ino,
		 _ret == 1);
}

END_TEST()

FN_SETUP(cleanup)
{
	CHECK(umount(MERGED_DIR));
	cleanup_overlay_tree();
}

END_SETUP()
