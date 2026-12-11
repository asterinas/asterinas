// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <unistd.h>

#include "../../common/test.h"

#define SECURITYFS_MAGIC 0x73636673UL
#define SECURITYFS_ROOT "/sys/kernel/security"
#define SECURITYFS_SECONDARY_MOUNT "/tmp/securityfs_mount"

FN_TEST(securityfs_mount_and_properties)
{
	struct stat st;
	struct statfs sfs;

	TEST_RES(stat(SECURITYFS_ROOT, &st),
		 S_ISDIR(st.st_mode) && st.st_uid == 0 && st.st_gid == 0);
	TEST_RES(statfs(SECURITYFS_ROOT, &sfs),
		 (unsigned long)sfs.f_type == SECURITYFS_MAGIC);

	TEST_ERRNO(open(SECURITYFS_ROOT "/should_fail", O_CREAT | O_WRONLY,
			0600),
		   EPERM);
	TEST_ERRNO(mkdir(SECURITYFS_ROOT "/should_fail_dir", 0755), EPERM);
}
END_TEST()

FN_TEST(securityfs_mounts_share_single_tree)
{
	struct stat st_primary;
	struct stat st_secondary;

	TEST_SUCC(stat(SECURITYFS_ROOT, &st_primary));
	TEST_SUCC(mkdir(SECURITYFS_SECONDARY_MOUNT, 0755));

	TEST_SUCC(mount("none", SECURITYFS_SECONDARY_MOUNT, "securityfs", 0,
			NULL));
	TEST_RES(stat(SECURITYFS_SECONDARY_MOUNT, &st_secondary),
		 st_secondary.st_dev == st_primary.st_dev &&
			 st_secondary.st_ino == st_primary.st_ino);

	TEST_SUCC(umount(SECURITYFS_SECONDARY_MOUNT));
	TEST_SUCC(rmdir(SECURITYFS_SECONDARY_MOUNT));
}
END_TEST()
