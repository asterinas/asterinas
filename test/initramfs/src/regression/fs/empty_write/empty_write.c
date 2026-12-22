/* SPDX-License-Identifier: MPL-2.0 */

#define _GNU_SOURCE
#include <fcntl.h>
#include <limits.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#include "../../common/test.h"

/* Use 2000-01-01 for atime and mtime to detect unintended updates without sleeping. */
#define OLD_TIMESTAMP_SEC 946684800
/* Exercise an offset well beyond the two-byte file. */
#define FAR_PAST_EOF 8192
/*
 * Keep the initial position distinct from every write offset so the test
 * detects pwrite or pwritev incorrectly moving the descriptor position.
 */
#define POSITIONAL_SEED 7

enum empty_write_op { OP_WRITE, OP_PWRITE, OP_PWRITEV };
static const char *const op_names[] = { "write", "pwrite", "pwritev" };

static char path[PATH_MAX];
/* Keep fixture writes buffered; io_fd may use O_DIRECT. */
static int fd;
static int io_fd;
static char empty_buffer[1];

static int same_time(struct timespec a, struct timespec b)
{
	return a.tv_sec == b.tv_sec && a.tv_nsec == b.tv_nsec;
}

/* Restores a two-byte file with an old mtime and seeks `io_fd` to `position`. */
static void reset_fixture(struct stat *before, off_t position)
{
	const struct timespec times[2] = { { OLD_TIMESTAMP_SEC, 0 },
					   { OLD_TIMESTAMP_SEC, 0 } };

	ASSERT_SUCC(ftruncate(fd, 0));
	ASSERT_RES(pwrite(fd, "hi", 2, 0), _ret == 2);

	ASSERT_SUCC(futimens(fd, times));

	ASSERT_SUCC(fstat(fd, before));
	ASSERT(before->st_size == 2);

	ASSERT_RES(lseek(io_fd, position, SEEK_SET), _ret == position);
}

static ssize_t empty_write(enum empty_write_op op, off_t offset)
{
	struct iovec iov[2] = {
		{ .iov_base = empty_buffer, .iov_len = 0 },
		{ .iov_base = empty_buffer, .iov_len = 0 },
	};

	switch (op) {
	case OP_WRITE:
		return write(io_fd, "", 0);
	case OP_PWRITE:
		return pwrite(io_fd, "", 0, offset);
	case OP_PWRITEV:
		return pwritev(io_fd, iov, 2, offset);
	}

	errno = EINVAL;
	return -1;
}

FN_BEFORE_ALL(create_file)
{
	const char *dir = getenv("TEST_TMPDIR") ?: "/tmp";
	const char *direct_env = getenv("TEST_DIRECT") ?: "0";
	int direct = strcmp(direct_env, "1") == 0;

	ASSERT_RES(snprintf(path, sizeof(path), "%s/empty-write-XXXXXX", dir),
		   _ret > 0 && (size_t)_ret < sizeof(path));
	fd = ASSERT_SUCC(mkstemp(path));
	io_fd = ASSERT_SUCC(open(path, O_RDWR | (direct ? O_DIRECT : 0)));
	fprintf(stderr, "fixture=%s mode=%s\n", dir,
		direct ? "direct" : "buffered");
}

FN_TEST(empty_writes_preserve_metadata_and_position)
{
	const enum empty_write_op ops[] = { OP_WRITE, OP_PWRITE, OP_PWRITEV };
	const off_t offsets[] = { 1, 2, FAR_PAST_EOF };

	for (size_t o = 0; o < sizeof(ops) / sizeof(ops[0]); o++) {
		for (size_t i = 0; i < sizeof(offsets) / sizeof(offsets[0]);
		     i++) {
			off_t position = ops[o] == OP_WRITE ? offsets[i] :
							      POSITIONAL_SEED;
			struct stat before, after;

			fprintf(stderr, "%s offset=%lld\n", op_names[ops[o]],
				(long long)offsets[i]);
			reset_fixture(&before, position);

			ASSERT_RES(empty_write(ops[o], offsets[i]), _ret == 0);

			ASSERT_SUCC(fstat(fd, &after));
			ASSERT(after.st_size == before.st_size);
			ASSERT(after.st_blocks == before.st_blocks);
			ASSERT_RES(same_time(before.st_atim, after.st_atim),
				   _ret);
			ASSERT_RES(same_time(before.st_mtim, after.st_mtim),
				   _ret);
			ASSERT_RES(same_time(before.st_ctim, after.st_ctim),
				   _ret);

			/* Empty writes must leave the descriptor position unchanged. */
			ASSERT_RES(lseek(io_fd, 0, SEEK_CUR), _ret == position);
		}
	}
}

FN_TEST(empty_writes_to_sysfs)
{
	const char *sysfs_attr = "/sys/kernel/cpu_byteorder";
	struct stat st;

	/* Temporarily allow opening this stable, read-only sysfs attribute for writing. */
	ASSERT_SUCC(stat(sysfs_attr, &st));
	ASSERT_SUCC(chmod(sysfs_attr, (st.st_mode & 07777) | S_IWUSR));
	int sysfs_fd = open(sysfs_attr, O_WRONLY);
	int open_errno = errno;
	ASSERT_SUCC(chmod(sysfs_attr, st.st_mode & 07777));
	errno = open_errno;
	ASSERT(sysfs_fd >= 0);

	ASSERT_RES(write(sysfs_fd, "", 0), _ret == 0);

	ASSERT_SUCC(close(sysfs_fd));
}

FN_TEST(empty_writes_to_cgroupfs)
{
	int cgroup_fd =
		ASSERT_SUCC(open("/sys/fs/cgroup/cgroup.procs", O_WRONLY));

	/* Empty writes must not reach the PID parser. */
	ASSERT_RES(write(cgroup_fd, "", 0), _ret == 0);

	ASSERT_SUCC(close(cgroup_fd));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(io_fd));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(path));
}
