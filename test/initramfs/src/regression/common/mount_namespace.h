/* SPDX-License-Identifier: MPL-2.0 */

#ifndef ASTER_REGRESSION_MOUNT_NAMESPACE_H
#define ASTER_REGRESSION_MOUNT_NAMESPACE_H

#include <sched.h>
#include <sys/mount.h>

/* A new namespace still propagates shared mounts back to the parent.
 * Keep temporary mounts private even if this worker exits before teardown. */
static inline int isolate_mount_namespace(void)
{
	if (unshare(CLONE_NEWNS) < 0)
		return -1;
	return mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL);
}

#endif /* ASTER_REGRESSION_MOUNT_NAMESPACE_H */
