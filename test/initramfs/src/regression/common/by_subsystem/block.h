/* SPDX-License-Identifier: MPL-2.0 */

#ifndef REGRESSION_BLOCK_H
#define REGRESSION_BLOCK_H

/**
 * Helpers for opening and mounting prepared regression block devices
 * on Asterinas and host Linux.
 *
 * On Asterinas, `open_block_device()` opens `/dev/vda` through `/dev/vdc`.
 * On host Linux, run from the repository root with a kernel that supports
 * `LOOP_CONFIGURE` to attach disk images under `./test/initramfs/build/`.
 * With `LO_FLAGS_AUTOCLEAR`, Linux detaches the loop device
 * when the last reference is released, even if the worker dies.
 * A mounted filesystem holds a reference until it is unmounted.
 *
 * Failure handling differs by platform:
 * on Asterinas, `open_block_device()` returns `-1` with `errno` set;
 * on host Linux, setup failures abort the caller via `ASSERT_SUCC()`.
 * `mount_block_device()`, `umount_block_device()`, and `close_block_device()`
 * return `0` on success or `-1` with `errno` set on failure.
 */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/mount.h>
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

#endif /* REGRESSION_BLOCK_H */
