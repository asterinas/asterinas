/* SPDX-License-Identifier: MPL-2.0 */

#ifndef BLOCK_DEVICE_H
#define BLOCK_DEVICE_H

/*
 * Utilities to operate block devices, which work in both guest Asterinas and
 * host Linux.
 *
 * By opening a block device via open_block_device(), the device will be opened
 * in guest Asterinas via /dev/vda (or similar) and in host Linux via
 * /dev/loop0 (or similar). These correspond to the same device image, where
 * the underlying file system is prepared as part of the build process.
 *
 * The device can be mounted using mount_block_device(). After use, the mount
 * can be cleaned up and the device can be closed via umount_block_device() and
 * close_block_device(), respectively.
 */

#include <sys/mount.h>
#include <stdio.h>
#include <fcntl.h>
#include <unistd.h>

enum block_device {
	BLOCK_VDA_EXT2,
	BLOCK_VDB_EXFAT,
	BLOCK_VDC_EXT2,
};

#ifdef __asterinas__

static int open_block_device(enum block_device dev)
{
	switch (dev) {
	case BLOCK_VDA_EXT2:
		return open("/dev/vda", O_RDWR);
	case BLOCK_VDB_EXFAT:
		return open("/dev/vdb", O_RDWR);
	case BLOCK_VDC_EXT2:
		return open("/dev/vdc", O_RDWR);
	}

	errno = ENODEV;
	return -1;
}

#else /* __asterinas__ */

#include <sys/ioctl.h>
#include <linux/loop.h>

#include "../test.h"

static int open_block_device(enum block_device dev)
{
	int img_fd, ctrl_fd, loop_fd;
	int id;
	char loop_path[20];

	img_fd = -1;
	switch (dev) {
	case BLOCK_VDA_EXT2:
		img_fd = ASSERT_SUCC(
			open("./test/initramfs/build/ext2.img", O_RDWR));
		break;
	case BLOCK_VDB_EXFAT:
		img_fd = ASSERT_SUCC(
			open("./test/initramfs/build/exfat.img", O_RDWR));
		break;
	case BLOCK_VDC_EXT2:
		img_fd = ASSERT_SUCC(
			open("./test/initramfs/build/ltp_dev.img", O_RDWR));
		break;
	}

	ctrl_fd = ASSERT_SUCC(open("/dev/loop-control", O_RDWR));
	id = ASSERT_SUCC(ioctl(ctrl_fd, LOOP_CTL_GET_FREE));
	ASSERT_SUCC(close(ctrl_fd));

	snprintf(loop_path, sizeof(loop_path), "/dev/loop%d", id);
	loop_fd = ASSERT_SUCC(open(loop_path, O_RDWR));
	// Let the kernel detach the loop device on the last close
	// even if the worker dies before teardown.
	struct loop_config config = { .fd = img_fd,
				      .info.lo_flags = LO_FLAGS_AUTOCLEAR };
	ASSERT_SUCC(ioctl(loop_fd, LOOP_CONFIGURE, &config));
	ASSERT_SUCC(close(img_fd));

	return loop_fd;
}

#endif /* __asterinas__ */

static int close_block_device(int fd)
{
	return close(fd);
}

static int __attribute__((unused)) mount_block_device(int fd, const char *path,
						      const char *fs, int flags)
{
	char buf[25];
	snprintf(buf, sizeof(buf), "/proc/self/fd/%d", fd);

	return mount(buf, path, fs, flags, NULL);
}

static int __attribute__((unused)) umount_block_device(const char *path)
{
	return umount(path);
}

#endif /* BLOCK_DEVICE_H */
