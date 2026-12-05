/* SPDX-License-Identifier: MPL-2.0 */

#ifndef FS_SAME_INODE_H
#define FS_SAME_INODE_H

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/env.h"

static inline int verify_same_inode(const char *source, const char *target)
{
	struct stat source_stat, target_stat;

	if (stat(source, &source_stat) < 0 || stat(target, &target_stat) < 0)
		return -1;
	if (source_stat.st_ino != target_stat.st_ino ||
	    source_stat.st_nlink != 2 || target_stat.st_nlink != 2) {
		errno = EIO;
		return -1;
	}

	return 0;
}

static inline int create_and_rename_hardlink(const char *source,
					     const char *target)
{
	int fd = open(source, O_CREAT | O_EXCL | O_WRONLY, 0644);
	if (fd < 0)
		return -1;
	if (close(fd) < 0 || link(source, target) < 0 ||
	    rename(source, target) < 0)
		return -1;

	return verify_same_inode(source, target);
}

#endif /* FS_SAME_INODE_H */
