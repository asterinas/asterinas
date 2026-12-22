// SPDX-License-Identifier: MPL-2.0

#ifndef SQFS_TEST_H
#define SQFS_TEST_H

/*
 * Shared machinery for the squashfs regression binaries.
 *
 * The ten positive images are attached as read-only virtio disks. Setup scans
 * /dev/vd* and reads only the 96-byte squashfs superblock to match each image by
 * its unique mkfs_time tag, compression id and block size, aborting immediately
 * if any image is missing or duplicated.
 *
 * Everything here is static inline, because both binaries include this header
 * and -Wall -Werror rejects unused file-scope helpers.
 */

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/types.h>
#include <sys/xattr.h>
#include <unistd.h>

#include "../../common/test.h"

#define SQFS_MOUNT_POINT "/test/squashfs"
#define SQFS_PATH_LEN 512
#define SQFS_DEVICE_LEN 32
#define SQFS_DIRENT_NAME_LEN 256
#define SQFS_SB_SIZE 96
/* Squashfs superblock magic, also reported by statfs as f_type. */
#define SQFS_MAGIC 0x73717368U
/*
 * Squashfs v4 superblock field offsets (bytes): s_magic at 0,
 * mkfs_time at 8, block_size at 12, and compression_id at 20.
 */
#define SQFS_SB_MKFS_TIME_OFF 8
#define SQFS_SB_BLOCK_SIZE_OFF 12
#define SQFS_SB_COMP_ID_OFF 20
#define SQFS_BLOCK_SIZE_4K 4096U
#define SQFS_BLOCK_SIZE_128K 131072U
#define SQFS_BLOCK_SIZE_1M 1048576U
#define SQFS_EPOCH 1700000000
#define SQFS_COMP_GZIP 1U
#define SQFS_COMP_LZ4 5U

/* Pattern tags and file size shared with gen_images.sh. */
#define SQFS_TAG_F_4K 1U
#define SQFS_TAG_F_ONEBLOCK 2U
#define SQFS_TAG_SHARED_A 3U
#define SQFS_TAG_SHARED_B 4U
#define SQFS_TAG_SHARED_C 5U
#define SQFS_TAG_EXACT128K 6U
#define SQFS_TAG_MULTI 7U
#define SQFS_MULTI_SIZE 267144

struct sqfs_frag_file {
	const char *path;
	size_t size;
	unsigned int tag;
};

static const struct sqfs_frag_file sqfs_frag_shared[] = {
	{ "/t_shared_a.txt", 100, SQFS_TAG_SHARED_A },
	{ "/t_shared_b.txt", 200, SQFS_TAG_SHARED_B },
	{ "/t_shared_c.txt", 300, SQFS_TAG_SHARED_C },
};

enum sqfs_image_id {
	SQFS_IMG_BASE_PLAIN = 0,
	SQFS_IMG_GZIP_FRAG,
	SQFS_IMG_GZIP_B4K_SPARSE,
	SQFS_IMG_GZIP_MIXED,
	SQFS_IMG_GZIP_LARGE_DIR,
	SQFS_IMG_LZ4_FRAG,
	SQFS_IMG_LZ4_HC_FRAG,
	SQFS_IMG_LZ4_B4K_SPARSE,
	SQFS_IMG_LZ4_B1M_SPARSE,
	SQFS_IMG_LZ4_MIXED_NOIX,
	SQFS_IMG_COUNT,
};

struct sqfs_image_spec {
	const char *name;
	uint32_t mkfs_time;
	uint16_t comp_id;
	uint32_t block_size;
};

static const struct sqfs_image_spec sqfs_image_specs[SQFS_IMG_COUNT] = {
	[SQFS_IMG_BASE_PLAIN] = { "base_plain.sqfs", 1700000001U,
				  SQFS_COMP_GZIP, SQFS_BLOCK_SIZE_128K },
	[SQFS_IMG_GZIP_FRAG] = { "gzip_frag.sqfs", 1700000002U, SQFS_COMP_GZIP,
				 SQFS_BLOCK_SIZE_128K },
	[SQFS_IMG_GZIP_B4K_SPARSE] = { "gzip_b4k_sparse.sqfs", 1700000003U,
				       SQFS_COMP_GZIP, SQFS_BLOCK_SIZE_4K },
	[SQFS_IMG_GZIP_MIXED] = { "gzip_mixed.sqfs", 1700000004U,
				  SQFS_COMP_GZIP, SQFS_BLOCK_SIZE_4K },
	[SQFS_IMG_GZIP_LARGE_DIR] = { "gzip_large_dir.sqfs", 1700000005U,
				      SQFS_COMP_GZIP, SQFS_BLOCK_SIZE_4K },
	[SQFS_IMG_LZ4_FRAG] = { "lz4_frag.sqfs", 1700000006U, SQFS_COMP_LZ4,
				SQFS_BLOCK_SIZE_128K },
	[SQFS_IMG_LZ4_HC_FRAG] = { "lz4_hc_frag.sqfs", 1700000007U,
				   SQFS_COMP_LZ4, SQFS_BLOCK_SIZE_128K },
	[SQFS_IMG_LZ4_B4K_SPARSE] = { "lz4_b4k_sparse.sqfs", 1700000008U,
				      SQFS_COMP_LZ4, SQFS_BLOCK_SIZE_4K },
	[SQFS_IMG_LZ4_B1M_SPARSE] = { "lz4_b1m_sparse.sqfs", 1700000009U,
				      SQFS_COMP_LZ4, SQFS_BLOCK_SIZE_1M },
	[SQFS_IMG_LZ4_MIXED_NOIX] = { "lz4_mixed_noix.sqfs", 1700000010U,
				      SQFS_COMP_LZ4, SQFS_BLOCK_SIZE_4K },
};

static char sqfs_devices[SQFS_IMG_COUNT][SQFS_DEVICE_LEN];

struct sqfs_dirent {
	char name[SQFS_DIRENT_NAME_LEN];
	unsigned char type;
	unsigned long long ino;
};

static inline uint16_t sqfs_le16(const unsigned char *p)
{
	return (uint16_t)p[0] | ((uint16_t)p[1] << 8);
}

static inline uint32_t sqfs_le32(const unsigned char *p)
{
	return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) |
	       ((uint32_t)p[3] << 24);
}

static inline ssize_t sqfs_pread_full(int fd, unsigned char *buf, size_t len,
				      off_t offset)
{
	size_t used = 0;

	while (used < len) {
		ssize_t got =
			pread(fd, buf + used, len - used, offset + (off_t)used);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (got == 0)
			break;
		used += (size_t)got;
	}
	return (ssize_t)used;
}

FN_SETUP(sqfs_discover_images)
{
	int letter;
	size_t index;

	for (letter = 'a'; letter <= 'z'; letter++) {
		char path[SQFS_DEVICE_LEN];
		unsigned char sb[SQFS_SB_SIZE];
		ssize_t got;
		uint32_t magic;
		uint32_t mkfs_time;
		uint32_t block_size;
		uint16_t comp_id;
		int fd;

		snprintf(path, sizeof(path), "/dev/vd%c", letter);
		fd = open(path, O_RDONLY);
		if (fd < 0)
			continue;
		got = sqfs_pread_full(fd, sb, sizeof(sb), 0);
		close(fd);
		if (got != SQFS_SB_SIZE)
			continue;
		magic = sqfs_le32(sb);
		if (magic != SQFS_MAGIC)
			continue;
		mkfs_time = sqfs_le32(sb + SQFS_SB_MKFS_TIME_OFF);
		block_size = sqfs_le32(sb + SQFS_SB_BLOCK_SIZE_OFF);
		comp_id = sqfs_le16(sb + SQFS_SB_COMP_ID_OFF);

		for (index = 0; index < SQFS_IMG_COUNT; index++) {
			if (sqfs_image_specs[index].mkfs_time != mkfs_time)
				continue;
			CHECK_WITH(comp_id,
				   _ret == sqfs_image_specs[index].comp_id);
			CHECK_WITH(block_size,
				   _ret == sqfs_image_specs[index].block_size);
			CHECK_WITH(sqfs_devices[index][0], _ret == '\0');
			snprintf(sqfs_devices[index],
				 sizeof(sqfs_devices[index]), "%.*s",
				 (int)sizeof(sqfs_devices[index]) - 1, path);
			break;
		}
	}

	for (index = 0; index < SQFS_IMG_COUNT; index++) {
		if (sqfs_devices[index][0] == '\0') {
			fprintf(stderr, "missing squashfs image: %s\n",
				sqfs_image_specs[index].name);
		}
		CHECK_WITH(sqfs_devices[index][0], _ret != '\0');
	}
}
END_SETUP()

static inline int sqfs_path(char *out, size_t capacity, const char *relative)
{
	int written = snprintf(out, capacity, SQFS_MOUNT_POINT "%s", relative);

	if (written < 0 || (size_t)written >= capacity) {
		errno = ENAMETOOLONG;
		return -1;
	}
	return 0;
}

static inline int sqfs_mount(enum sqfs_image_id id)
{
	const char *device;

	if ((unsigned int)id >= SQFS_IMG_COUNT || sqfs_devices[id][0] == '\0') {
		errno = ENODEV;
		return -1;
	}
	device = sqfs_devices[id];
	if (mkdir(SQFS_MOUNT_POINT, 0755) != 0 && errno != EEXIST)
		return -1;
	errno = 0;
	return mount(device, SQFS_MOUNT_POINT, "squashfs", MS_RDONLY, "");
}

static inline int sqfs_umount(void)
{
	if (umount(SQFS_MOUNT_POINT) != 0)
		return -1;
	if (rmdir(SQFS_MOUNT_POINT) != 0 && errno != ENOENT)
		return -1;
	errno = 0;
	return 0;
}

static inline int sqfs_lstat(const char *relative, struct stat *status)
{
	char path[SQFS_PATH_LEN];

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	return lstat(path, status);
}

/*
 * Compares the five common fields of a mounted inode. uid/gid are checked
 * separately by the caller when the id table is the point of the test.
 */
static inline int sqfs_stat_is(const char *relative, unsigned int mode,
			       long long size, unsigned long long nlink,
			       long long blocks, unsigned long long rdev)
{
	struct stat status;

	if (sqfs_lstat(relative, &status) != 0)
		return -1;
	errno = 0;
	if ((unsigned int)status.st_mode != mode || status.st_size != size ||
	    (unsigned long long)status.st_nlink != nlink ||
	    status.st_blocks != blocks ||
	    (unsigned long long)status.st_rdev != rdev)
		return 1;
	return 0;
}

static inline int sqfs_owner_is(const char *relative, unsigned int uid,
				unsigned int gid)
{
	struct stat status;

	if (sqfs_lstat(relative, &status) != 0)
		return -1;
	errno = 0;
	if ((unsigned int)status.st_uid != uid ||
	    (unsigned int)status.st_gid != gid)
		return 1;
	return 0;
}

/*
 * Asserts that the file ends at offset: a one-byte pread there must report
 * end-of-file (zero bytes) without an error.
 */
static inline int sqfs_check_eof(const char *relative, long long offset)
{
	char path[SQFS_PATH_LEN];
	unsigned char byte;
	ssize_t got;
	int fd;
	int error;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	errno = 0;
	got = pread(fd, &byte, 1, offset);
	error = errno;
	close(fd);
	if (got < 0 || (got == 0 && error != 0)) {
		errno = error;
		return -1;
	}
	if (got != 0) {
		errno = 0;
		return 1;
	}
	return 0;
}

typedef int (*sqfs_chunk_matcher_t)(const unsigned char *buf, size_t len,
				    long long offset, const void *ctx);

/*
 * Reads length bytes from offset in chunks and checks each chunk with matcher.
 * A short read or a matcher failure returns 1 with errno cleared; only a
 * syscall error returns -1 with errno preserved.
 */
static inline int sqfs_check_range(const char *relative, long long offset,
				   size_t length, sqfs_chunk_matcher_t matcher,
				   const void *ctx)
{
	char path[SQFS_PATH_LEN];
	unsigned char buffer[4096];
	size_t total = 0;
	long long position = offset;
	int mismatch = 0;
	int fd;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	while (total < length) {
		size_t step = length - total;
		ssize_t got;

		if (step > sizeof(buffer))
			step = sizeof(buffer);
		got = sqfs_pread_full(fd, buffer, step, (off_t)position);
		if (got < 0) {
			int saved = errno;

			close(fd);
			errno = saved;
			return -1;
		}
		if (got == 0)
			break;
		if (!matcher(buffer, (size_t)got, position, ctx))
			mismatch = 1;
		total += (size_t)got;
		position += got;
	}
	close(fd);
	errno = 0;
	if (total != length)
		return 1;
	return mismatch;
}

static inline int sqfs_match_fill(const unsigned char *buf, size_t len,
				  long long offset, const void *ctx)
{
	unsigned char value = *(const unsigned char *)ctx;
	size_t index;

	(void)offset;
	for (index = 0; index < len; index++) {
		if (buf[index] != value)
			return 0;
	}
	return 1;
}

/*
 * Asserts that length bytes from offset are all value. A short read or a
 * differing byte is a plain failure with errno cleared; only a syscall error
 * leaves errno set.
 */
static inline int sqfs_check_fill(const char *relative, long long offset,
				  size_t length, unsigned char value)
{
	return sqfs_check_range(relative, offset, length, sqfs_match_fill,
				&value);
}

static inline int sqfs_match_text(const unsigned char *buf, size_t len,
				  long long offset, const void *ctx)
{
	const char *want = ctx;

	return memcmp(buf, want + offset, len) == 0;
}

/* Asserts that the first length bytes of a file equal want. */
static inline int sqfs_check_text(const char *relative, const char *want,
				  size_t length)
{
	return sqfs_check_range(relative, 0, length, sqfs_match_text, want);
}

/*
 * Validates buf against the deterministic 16-byte line pattern
 * "%06u:%08llx\n" starting at file byte offset.
 */
static inline int sqfs_pattern_match(const unsigned char *buf, size_t len,
				     long long offset, unsigned int tag)
{
	char line[17];
	long long last_line = -1;
	size_t index;

	for (index = 0; index < len; index++) {
		long long pos = offset + (long long)index;
		long long line_idx = pos / 16;

		if (line_idx != last_line) {
			snprintf(line, sizeof(line), "%06u:%08llx\n", tag,
				 (unsigned long long)line_idx);
			last_line = line_idx;
		}
		if (buf[index] != (unsigned char)line[pos % 16])
			return 0;
	}
	return 1;
}

static inline int sqfs_match_pattern_ctx(const unsigned char *buf, size_t len,
					 long long offset, const void *ctx)
{
	return sqfs_pattern_match(buf, len, offset, *(const unsigned int *)ctx);
}

static inline int sqfs_check_pattern(const char *relative, long long offset,
				     size_t length, unsigned int tag)
{
	return sqfs_check_range(relative, offset, length,
				sqfs_match_pattern_ctx, &tag);
}

static inline int sqfs_readdir(const char *relative, struct sqfs_dirent *out,
			       size_t capacity, size_t *count)
{
	char path[SQFS_PATH_LEN];
	struct dirent *entry;
	size_t used = 0;
	DIR *dir;

	*count = 0;
	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	dir = opendir(path);
	if (dir == NULL)
		return -1;
	errno = 0;
	while ((entry = readdir(dir)) != NULL) {
		if (used >= capacity) {
			closedir(dir);
			errno = ENOSPC;
			return -1;
		}
		snprintf(out[used].name, sizeof(out[used].name), "%.*s",
			 (int)sizeof(out[used].name) - 1, entry->d_name);
		out[used].type = entry->d_type;
		out[used].ino = entry->d_ino;
		used++;
		errno = 0;
	}
	if (errno != 0) {
		int saved = errno;

		closedir(dir);
		errno = saved;
		return -1;
	}
	if (closedir(dir) != 0)
		return -1;
	*count = used;
	errno = 0;
	return 0;
}

static inline int sqfs_xattr_list_has(const char *list, size_t len,
				      const char *target)
{
	size_t pos = 0;

	while (pos < len) {
		const char *entry = list + pos;
		size_t entry_len = strnlen(entry, len - pos);

		if (entry_len == len - pos)
			return 0;
		if (strcmp(entry, target) == 0)
			return 1;
		pos += entry_len + 1;
	}
	return 0;
}

#endif
