// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <linux/mount.h>
#include <linux/stat.h>
#include <stdint.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/by_subsystem/mount_namespace.h"
#include "../../common/test.h"

#define MNT_UNIQUE_ID_MIN ((1ULL << 31) + 1)

#define LM_PARENT "/tmp/lm_parent"
#define LM_CHILD "/tmp/lm_parent/child"

FN_BEFORE_ALL(setup)
{
	ASSERT_SUCC(isolate_mount_namespace());
	ASSERT_SUCC(mkdir(LM_PARENT, 0755));
	ASSERT_SUCC(mount("tmpfs", LM_PARENT, "tmpfs", 0, NULL));
	ASSERT_SUCC(mkdir(LM_CHILD, 0755));
	ASSERT_SUCC(mount("tmpfs", LM_CHILD, "tmpfs", 0, NULL));
}

static uint64_t mount_unique_id(const char *path)
{
	struct statx stx;
	int r = statx(AT_FDCWD, path, 0, STATX_MNT_ID_UNIQUE, &stx);
	if (r < 0) {
		return 0;
	}
	return stx.stx_mnt_id;
}

FN_TEST(listmount_lsmt_root_lists_root_descendants)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = LSMT_ROOT,
	};
	uint64_t ids[16];
	ASSERT_RES(syscall(SYS_listmount, &req, ids, 16, 0), _ret >= 1);
}

FN_TEST(listmount_lists_descendants_of_specific_parent)
{
	uint64_t parent_uid = mount_unique_id(LM_PARENT);
	ASSERT(parent_uid != 0);
	uint64_t child_uid = mount_unique_id(LM_CHILD);
	ASSERT(child_uid != 0);

	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = parent_uid,
	};
	uint64_t ids[16];
	ASSERT_RES(syscall(SYS_listmount, &req, ids, 16, 0), _ret == 1);
	ASSERT(ids[0] == child_uid);
}

FN_TEST(listmount_cursor_paginates)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = LSMT_ROOT,
	};
	uint64_t first[16];
	long n_total = ASSERT_RES(syscall(SYS_listmount, &req, first, 16, 0),
				  _ret >= 2);

	for (long i = 1; i < n_total; i++) {
		ASSERT(first[i] > first[i - 1]);
	}

	req.param = first[0];
	uint64_t rest[16];
	ASSERT_RES(syscall(SYS_listmount, &req, rest, 16, 0),
		   _ret == n_total - 1);
}

FN_TEST(listmount_reverse_inverts_order)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = LSMT_ROOT,
	};
	uint64_t asc[16];
	long n_asc =
		ASSERT_RES(syscall(SYS_listmount, &req, asc, 16, 0), _ret >= 2);
	uint64_t desc[16];
	long n_desc = ASSERT_RES(syscall(SYS_listmount, &req, desc, 16,
					 LISTMOUNT_REVERSE),
				 _ret == n_asc);
	ASSERT(asc[0] == desc[n_desc - 1]);
	ASSERT(asc[n_asc - 1] == desc[0]);
}

FN_TEST(listmount_rejects_unmounted_parent)
{
	uint64_t child_uid = mount_unique_id(LM_CHILD);
	ASSERT(child_uid != 0);
	ASSERT_SUCC(chdir(LM_CHILD));
	ASSERT_SUCC(umount(LM_CHILD));

	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = child_uid,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0), ENOENT);

	ASSERT_SUCC(chdir("/"));
	ASSERT_SUCC(mount("tmpfs", LM_CHILD, "tmpfs", 0, NULL));
}

FN_TEST(listmount_rejects_unknown_flags)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = LSMT_ROOT,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0xFFFFFFFEU), EINVAL);
}

FN_TEST(listmount_rejects_excessive_nr_mnt_ids)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = LSMT_ROOT,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1000001, 0), EOVERFLOW);
}

FN_TEST(listmount_rejects_undersized_req)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0 - 1,
		.mnt_id = LSMT_ROOT,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0), EINVAL);
}

FN_TEST(listmount_rejects_oversized_req)
{
	// Pretending to be a future VER1-sized request must be rejected, not
	// silently truncated to VER0 semantics.
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0 + 8,
		.mnt_id = LSMT_ROOT,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0), EINVAL);
}

FN_TEST(listmount_rejects_nonzero_spare)
{
	// The second u32 is named `spare` in older headers and `mnt_ns_fd` in
	// newer ones.
	struct mnt_id_req req = {
		MNT_ID_REQ_SIZE_VER0,
		1,
		LSMT_ROOT,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0), EINVAL);
}

FN_TEST(listmount_rejects_invalid_mnt_ids_buffer)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = LSMT_ROOT,
	};
	// A pointer past the user-space boundary fails the early buffer
	// validation, returning EFAULT before any namespace work.
	uint64_t *bogus = (uint64_t *)-1;
	ASSERT_ERRNO(syscall(SYS_listmount, &req, bogus, 16, 0), EFAULT);
}

FN_TEST(listmount_rejects_out_of_range_mnt_id)
{
	// IDs below `MNT_UNIQUE_ID_MIN` are outside the unique mount ID range.
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = 0,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0), EINVAL);

	req.mnt_id = MNT_UNIQUE_ID_MIN - 1;
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0), EINVAL);
}

FN_TEST(listmount_rejects_out_of_range_param)
{
	struct mnt_id_req req = {
		.size = MNT_ID_REQ_SIZE_VER0,
		.mnt_id = LSMT_ROOT,
		.param = MNT_UNIQUE_ID_MIN - 1,
	};
	uint64_t ids[1];
	ASSERT_ERRNO(syscall(SYS_listmount, &req, ids, 1, 0), EINVAL);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(umount(LM_CHILD));
	ASSERT_SUCC(rmdir(LM_CHILD));
	ASSERT_SUCC(umount(LM_PARENT));
	ASSERT_SUCC(rmdir(LM_PARENT));
}
