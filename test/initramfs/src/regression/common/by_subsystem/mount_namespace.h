/* SPDX-License-Identifier: MPL-2.0 */

#ifndef REGRESSION_MOUNT_NAMESPACE_H
#define REGRESSION_MOUNT_NAMESPACE_H

#include <sched.h>
#include <sys/mount.h>

/**
 * Isolates the calling thread's mount changes from the rest of the system.
 *
 * Callers must `#define _GNU_SOURCE` before the first `#include`
 * (including before `common/test.h`) for `unshare()` and `CLONE_NEWNS`.
 *
 * A new mount namespace can still propagate mounts through shared mounts.
 * This helper recursively makes `/` private (`MS_REC | MS_PRIVATE`)
 * to prevent propagation, which isolates mounts
 * but not files created on shared filesystems.
 *
 * Requires `CAP_SYS_ADMIN` and `/` to be a mount point.
 * Call this on the worker's main thread (in setup or a test case)
 * or in a child process, before creating threads.
 * `unshare(CLONE_NEWNS)` affects only the calling thread
 * and implicitly unshares `CLONE_FS`.
 *
 * Returns `0` on success, or `-1` with `errno` set on failure.
 * If `unshare()` succeeds and `mount()` fails,
 * the caller remains in the new mount namespace.
 */
static inline int isolate_mount_namespace(void)
{
	if (unshare(CLONE_NEWNS) < 0)
		return -1;
	return mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL);
}

#endif /* REGRESSION_MOUNT_NAMESPACE_H */
