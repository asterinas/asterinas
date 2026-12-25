// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_opaque_redirect"
#define L1_DIR BASE_DIR "/lower1"

#include <sys/xattr.h>

#include "ovl_common.h"

#define REDIRECT_XATTR "trusted.overlay.redirect"
#define OPAQUE_XATTR "trusted.overlay.opaque"

/*
 * An opaque directory ends the scan of every deeper layer, and its own
 * redirect record is not read: the carrier's redirect names no lower entry to
 * merge. The current layer still resolves the remaining suffix below the
 * carrier, and a descendant component's absolute redirect still reopens the
 * scan. A relative record or a malformed one on the carrier changes nothing.
 *
 * Layer 1 holds the opaque carriers; layer 2 holds the decoys that only a
 * wrongly merged deeper layer could expose. The upper aliases redirect into
 * layer 1 before the mount.
 */
static int mount_opaque_overlay(void)
{
	char options[512];

	snprintf(options, sizeof(options),
		 "lowerdir=%s:%s,upperdir=%s,workdir=%s,redirect_dir=on",
		 LOWER_DIR, L1_DIR, UPPER_DIR, WORK_DIR);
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

/* Writes `value` as the private record `name` on `path`. */
static void create_record(const char *path, const char *name, const char *value)
{
	ASSERT_SUCC(setxattr(path, name, value, strlen(value), 0));
}

static void create_lower_tree(void)
{
	/* An opaque carrier whose own absolute redirect must be ignored. */
	create_dir(LOWER_DIR "/opq");
	write_file(LOWER_DIR "/opq/d", "opq-d");
	create_dir(LOWER_DIR "/opq/rest");
	write_file(LOWER_DIR "/opq/rest/keep", "rest-keep");
	create_dir(LOWER_DIR "/opq/sub");
	create_record(LOWER_DIR "/opq", OPAQUE_XATTR, "y");
	create_record(LOWER_DIR "/opq", REDIRECT_XATTR, "/decoy");
	create_record(LOWER_DIR "/opq/sub", REDIRECT_XATTR, "/real");

	/* An opaque carrier with no redirect is still a landing. */
	create_dir(LOWER_DIR "/plainopq");
	write_file(LOWER_DIR "/plainopq/d", "plain-d");
	create_record(LOWER_DIR "/plainopq", OPAQUE_XATTR, "y");

	/* Relative records on an opaque carrier are ignored too. */
	create_dir(LOWER_DIR "/relopq");
	create_dir(LOWER_DIR "/relopq/d");
	write_file(LOWER_DIR "/relopq/d/want", "want");
	create_record(LOWER_DIR "/relopq", OPAQUE_XATTR, "y");
	create_record(LOWER_DIR "/relopq", REDIRECT_XATTR, "renamed");

	create_dir(LOWER_DIR "/relfin");
	write_file(LOWER_DIR "/relfin/d", "relfin-d");
	create_record(LOWER_DIR "/relfin", OPAQUE_XATTR, "y");
	create_record(LOWER_DIR "/relfin", REDIRECT_XATTR, "renamed");

	/* A malformed record must not be decoded on the carrier. */
	create_dir(LOWER_DIR "/badopq");
	write_file(LOWER_DIR "/badopq/ok", "ok");
	create_record(LOWER_DIR "/badopq", OPAQUE_XATTR, "y");
	create_record(LOWER_DIR "/badopq", REDIRECT_XATTR, "bad/name");
}

static void create_deeper_lower_tree(void)
{
	/* The decoys that only a wrongly merged deeper layer could expose. */
	create_dir(L1_DIR "/decoy");
	write_file(L1_DIR "/decoy/c", "decoy-c");
	create_dir(L1_DIR "/decoy/rest");
	write_file(L1_DIR "/decoy/rest/x", "wrong");

	/* The target a descendant component's absolute redirect still names. */
	create_dir(L1_DIR "/real");
	write_file(L1_DIR "/real/x", "real-x");

	/* The target a wrongly applied relative redirect would name. */
	create_dir(L1_DIR "/renamed");
	create_dir(L1_DIR "/renamed/d");
	write_file(L1_DIR "/renamed/d/x", "wrong");
}

static void create_upper_aliases(void)
{
	create_dir(UPPER_DIR "/alias");
	create_record(UPPER_DIR "/alias", REDIRECT_XATTR, "/opq");

	create_dir(UPPER_DIR "/alias2");
	create_record(UPPER_DIR "/alias2", REDIRECT_XATTR, "/opq/rest");

	create_dir(UPPER_DIR "/desc");
	create_record(UPPER_DIR "/desc", REDIRECT_XATTR, "/opq/sub");

	create_dir(UPPER_DIR "/plain");
	create_record(UPPER_DIR "/plain", REDIRECT_XATTR, "/plainopq");

	create_dir(UPPER_DIR "/rel");
	create_record(UPPER_DIR "/rel", REDIRECT_XATTR, "/relopq/d");

	create_dir(UPPER_DIR "/relfinal");
	create_record(UPPER_DIR "/relfinal", REDIRECT_XATTR, "/relfin");

	create_dir(UPPER_DIR "/bad");
	create_record(UPPER_DIR "/bad", REDIRECT_XATTR, "/badopq");
}

FN_BEFORE_ALL(init)
{
	create_overlay_dirs();
	create_dir(L1_DIR);
	create_lower_tree();
	create_deeper_lower_tree();
	create_upper_aliases();
	ASSERT_SUCC(mount_opaque_overlay());
}

FN_TEST(opaque_carrier_landing_and_descent)
{
	struct stat st;

	/* A final opaque carrier is a landing and keeps its same-layer children. */
	ASSERT_RES(content_matches(MERGED_DIR "/plain/d", "plain-d"),
		   _ret == 1);
	ASSERT_RES(content_matches(MERGED_DIR "/alias/d", "opq-d"), _ret == 1);
	/* The carrier's own absolute record must not merge the deeper decoy. */
	ASSERT_ERRNO(lstat(MERGED_DIR "/alias/c", &st), ENOENT);

	/* A remount must reach the same results: the scan is not a cache artifact. */
	ASSERT_SUCC(umount(MERGED_DIR));
	ASSERT_SUCC(mount_opaque_overlay());
	ASSERT_RES(content_matches(MERGED_DIR "/plain/d", "plain-d"),
		   _ret == 1);
	ASSERT_RES(content_matches(MERGED_DIR "/alias/d", "opq-d"), _ret == 1);
	ASSERT_ERRNO(lstat(MERGED_DIR "/alias/c", &st), ENOENT);
}

FN_TEST(opaque_non_final_absolute_ignored)
{
	struct stat st;

	/* The non-final carrier still resolves the remaining suffix in its own layer. */
	ASSERT_RES(content_matches(MERGED_DIR "/alias2/keep", "rest-keep"),
		   _ret == 1);
	/* A non-final carrier must not rewrite its suffix nor merge the decoy. */
	ASSERT_ERRNO(lstat(MERGED_DIR "/alias2/x", &st), ENOENT);
}

FN_TEST(opaque_relative_redirects_ignored)
{
	struct stat st;

	/* A final relative record is inert; the carrier is still a landing. */
	ASSERT_RES(content_matches(MERGED_DIR "/relfinal/d", "relfin-d"),
		   _ret == 1);
	/* A non-final relative record is ignored: the original components descend. */
	ASSERT_RES(content_matches(MERGED_DIR "/rel/want", "want"), _ret == 1);
	/* The barrier still holds, so the renamed decoy is not merged. */
	ASSERT_ERRNO(lstat(MERGED_DIR "/rel/x", &st), ENOENT);
}

FN_TEST(descendant_absolute_redirect_reopens)
{
	/* A descendant component's absolute redirect clears the barrier. */
	ASSERT_RES(content_matches(MERGED_DIR "/desc/x", "real-x"), _ret == 1);
}

FN_TEST(opaque_redirect_record_not_read)
{
	/* A malformed record on the carrier must not produce an error. */
	ASSERT_RES(content_matches(MERGED_DIR "/bad/ok", "ok"), _ret == 1);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(MERGED_DIR));
	ASSERT_SUCC(remove_tree(UPPER_DIR));
	ASSERT_SUCC(remove_tree(WORK_DIR));
	ASSERT_SUCC(rmdir(MERGED_DIR));
	ASSERT_SUCC(remove_tree(LOWER_DIR));
	ASSERT_SUCC(remove_tree(L1_DIR));
	ASSERT_SUCC(rmdir(BASE_DIR));
}
