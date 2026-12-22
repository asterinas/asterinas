// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <unistd.h>
#include "../../common/mount_namespace.h"
#include "../../common/test.h"

#define DEVPTS_MOUNT "/tmp"
#define PTMX_PATH DEVPTS_MOUNT "/ptmx"

static int master;
static char slave_path[128];

FN_BEFORE_ALL(mount_devpts)
{
	ASSERT_SUCC(isolate_mount_namespace());

	// Mount over an existing directory in this private namespace so an
	// interrupted worker leaves no mount point on the shared filesystem.
	ASSERT_SUCC(mount("devpts", DEVPTS_MOUNT, "devpts", 0, NULL));
	master = ASSERT_SUCC(open(PTMX_PATH, O_RDWR));

	int index;
	ASSERT_SUCC(ioctl(master, TIOCGPTN, &index));
	memset(slave_path, 0, sizeof(slave_path));
	sprintf(slave_path, DEVPTS_MOUNT "/%d", index);

	int lock = 0;
	ASSERT_SUCC(ioctl(master, TIOCSPTLCK, &lock));
}

FN_TEST(open_peer_from_master_mount)
{
	int peer = ASSERT_SUCC(ioctl(master, TIOCGPTPEER, O_RDWR));
	struct stat peer_stat;
	struct stat path_stat;
	ASSERT_SUCC(fstat(peer, &peer_stat));
	ASSERT_RES(stat(slave_path, &path_stat),
		   peer_stat.st_dev == path_stat.st_dev &&
			   peer_stat.st_ino == path_stat.st_ino);
	ASSERT_SUCC(close(peer));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(master));
	ASSERT_SUCC(umount(DEVPTS_MOUNT));
}
