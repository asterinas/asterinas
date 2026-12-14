/* SPDX-License-Identifier: MPL-2.0 */

#ifndef REGRESSION_MOUNT_NAMESPACE_H
#define REGRESSION_MOUNT_NAMESPACE_H

#include <sched.h>
#include <sys/mount.h>

/*
 * Isolates this worker's mount changes from the rest of the system.
 *
 * A new namespace can still propagate mounts through shared directories.
 * This helper makes the whole mount tree private to prevent that.
 * This isolates mounts, not files created on shared filesystems.
 *
 * Returns 0 on success or -1 with `errno` set on failure.
 */
static inline int isolate_mount_namespace(void)
{
	if (unshare(CLONE_NEWNS) < 0)
		return -1;
	return mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL);
}

#endif /* REGRESSION_MOUNT_NAMESPACE_H */
