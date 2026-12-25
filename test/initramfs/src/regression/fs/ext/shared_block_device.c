// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"
#include "../../common/by_subsystem/block.h"

#define PRIMARY_MOUNT "/tmp/shared_block_device_primary"
#define SECONDARY_MOUNT "/tmp/shared_block_device_secondary"
#define TEST_FILE "shared_instance_test"
#define PRIMARY_FILE PRIMARY_MOUNT "/" TEST_FILE
#define SECONDARY_FILE SECONDARY_MOUNT "/" TEST_FILE

FN_BEFORE_ALL(create_mount_dirs)
{
	ASSERT_SUCC(mkdir(PRIMARY_MOUNT, 0755));
	ASSERT_SUCC(mkdir(SECONDARY_MOUNT, 0755));

	ASSERT_SUCC(isolate_mount_namespace());
}

FN_TEST(mounts_of_same_block_device_share_filesystem)
{
	const char *payload = "shared ext2 instance";
	const size_t payload_len = strlen(payload);
	char buffer[sizeof("shared ext2 instance")] = { 0 };

	int block_device_fd = ASSERT_SUCC(open_block_device(BLOCK_VDC_EXT2));

	/*
	 * Mount the same ext2 block device twice.
	 * Both mount points should refer to one shared filesystem instance.
	 */
	ASSERT_SUCC(
		mount_block_device(block_device_fd, PRIMARY_MOUNT, "ext2", 0));
	ASSERT_SUCC(mount_block_device(block_device_fd, SECONDARY_MOUNT, "ext2",
				       0));

	ASSERT_ERRNO(open(SECONDARY_FILE, O_RDONLY), ENOENT);

	/* A file created from the primary mount must be visible from the other. */
	int file_fd = ASSERT_SUCC(
		open(PRIMARY_FILE, O_CREAT | O_EXCL | O_WRONLY, 0644));
	ssize_t written = write(file_fd, payload, payload_len);
	int writer_closed = close(file_fd);

	ssize_t nread = -1;
	int reader_closed = -1;
	file_fd = open(SECONDARY_FILE, O_RDONLY);
	if (file_fd >= 0) {
		nread = read(file_fd, buffer, sizeof(buffer));
		reader_closed = close(file_fd);
	}

	/* Removing the file from the secondary mount must remove the same inode. */
	int removed = unlink(SECONDARY_FILE);
	int remaining = open(PRIMARY_FILE, O_RDONLY);
	bool missing = remaining == -1 && errno == ENOENT;
	if (remaining >= 0)
		close(remaining);
	if (!missing)
		unlink(PRIMARY_FILE);

	ASSERT(written == (ssize_t)payload_len);
	ASSERT(writer_closed == 0);
	ASSERT(file_fd >= 0);
	ASSERT(nread == (ssize_t)payload_len);
	ASSERT(memcmp(buffer, payload, payload_len) == 0);
	ASSERT(reader_closed == 0);
	ASSERT(removed == 0);
	ASSERT(missing);

	ASSERT_SUCC(umount_block_device(SECONDARY_MOUNT));
	ASSERT_SUCC(umount_block_device(PRIMARY_MOUNT));
	ASSERT_SUCC(close_block_device(block_device_fd));
}

FN_TEST(mounts_of_same_block_device_reject_different_readonly_flags)
{
	int block_device_fd = ASSERT_SUCC(open_block_device(BLOCK_VDC_EXT2));

	ASSERT_SUCC(mount_block_device(block_device_fd, PRIMARY_MOUNT, "ext2",
				       MS_RDONLY));
	ASSERT_ERRNO(mount_block_device(block_device_fd, SECONDARY_MOUNT,
					"ext2", 0),
		     EBUSY);
	ASSERT_SUCC(umount_block_device(PRIMARY_MOUNT));

	ASSERT_SUCC(close_block_device(block_device_fd));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(rmdir(PRIMARY_MOUNT));
	ASSERT_SUCC(rmdir(SECONDARY_MOUNT));
}
