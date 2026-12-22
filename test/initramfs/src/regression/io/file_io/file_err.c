// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/test.h"
#include <stdint.h>
#include <fcntl.h>
#include <limits.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

static int fd;

FN_BEFORE_ALL(open)
{
	fd = ASSERT_SUCC(open("/etc/passwd", O_RDONLY));
}

FN_TEST(open_exceeds_rlimit)
{
	struct rlimit old_rlim, rlim;

	ASSERT_SUCC(getrlimit(RLIMIT_NOFILE, &old_rlim));
	int new_fd = ASSERT_SUCC(open("/etc/passwd", O_RDONLY));
	rlim = old_rlim;
	rlim.rlim_cur = new_fd + 1;
	ASSERT_SUCC(setrlimit(RLIMIT_NOFILE, &rlim));

	ASSERT_ERRNO(open("/etc/passwd", O_RDONLY), EMFILE);

	// Closing an FD below the limit makes room for another open.
	ASSERT_SUCC(close(new_fd));
	ASSERT_RES(open("/etc/passwd", O_RDONLY), _ret == new_fd);

	ASSERT_SUCC(setrlimit(RLIMIT_NOFILE, &old_rlim));
	ASSERT_SUCC(close(new_fd));
}

FN_TEST(dup_out_of_range)
{
	// `-1` is out of the allowed range for file descriptors.
	ASSERT_ERRNO(dup2(fd, -1), EBADF);
}

FN_TEST(dup_invalid_old_preserves_new)
{
	char buf[1];
	int new_fd = ASSERT_SUCC(dup(fd));

	ASSERT_ERRNO(dup2(-1, new_fd), EBADF);
	ASSERT_RES(read(new_fd, buf, sizeof(buf)), _ret == 1);

	ASSERT_ERRNO(syscall(SYS_dup3, -1, new_fd, 0), EBADF);
	ASSERT_RES(read(new_fd, buf, sizeof(buf)), _ret == 1);

	ASSERT_SUCC(close(new_fd));
}

FN_TEST(dupfd_exceeds_rlimit)
{
	struct rlimit old_rlim, rlim;

	ASSERT_SUCC(getrlimit(RLIMIT_NOFILE, &old_rlim));
	rlim = old_rlim;
	rlim.rlim_cur = 64;
	ASSERT_SUCC(setrlimit(RLIMIT_NOFILE, &rlim));

	// `F_DUPFD` and `F_DUPFD_CLOEXEC` fail with `EINVAL` if the minimum FD is
	// not below `RLIMIT_NOFILE`, instead of growing the FD table to that size.
	ASSERT_ERRNO(fcntl(fd, F_DUPFD, 64), EINVAL);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD_CLOEXEC, 64), EINVAL);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD, INT_MAX), EINVAL);

	ASSERT_RES(fcntl(fd, F_DUPFD, 63), _ret == 63);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD, 63), EMFILE);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD_CLOEXEC, 63), EMFILE);
	ASSERT_SUCC(close(63));
	ASSERT_RES(fcntl(fd, F_DUPFD_CLOEXEC, 63), _ret == 63);
	ASSERT_RES(fcntl(63, F_GETFD), _ret == FD_CLOEXEC);
	ASSERT_SUCC(close(63));

	// Source-FD validation takes precedence over either invalid minimum.
	ASSERT_ERRNO(fcntl(63, F_DUPFD, 64), EBADF);
	ASSERT_ERRNO(fcntl(63, F_DUPFD_CLOEXEC, 64), EBADF);
	ASSERT_ERRNO(fcntl(63, F_DUPFD, -1), EBADF);
	ASSERT_ERRNO(fcntl(63, F_DUPFD_CLOEXEC, -1), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD, -1), EINVAL);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD_CLOEXEC, -1), EINVAL);

	ASSERT_SUCC(setrlimit(RLIMIT_NOFILE, &old_rlim));
}

FN_TEST(dup_zero_rlimit)
{
	struct rlimit old_rlim, rlim;

	int closed_fd = ASSERT_SUCC(dup(fd));
	ASSERT_SUCC(close(closed_fd));

	ASSERT_SUCC(getrlimit(RLIMIT_NOFILE, &old_rlim));
	rlim = old_rlim;
	rlim.rlim_cur = 0;
	ASSERT_SUCC(setrlimit(RLIMIT_NOFILE, &rlim));

	// Existing FDs remain valid, but no new FD can be allocated.
	ASSERT_ERRNO(dup(fd), EMFILE);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD, 0), EINVAL);
	ASSERT_ERRNO(fcntl(fd, F_DUPFD_CLOEXEC, 0), EINVAL);
	ASSERT_ERRNO(dup(closed_fd), EBADF);
	ASSERT_ERRNO(fcntl(closed_fd, F_DUPFD, 0), EBADF);
	ASSERT_ERRNO(fcntl(closed_fd, F_DUPFD_CLOEXEC, 0), EBADF);

	ASSERT_SUCC(setrlimit(RLIMIT_NOFILE, &old_rlim));
}

FN_TEST(flock_overflow)
{
	struct flock fl;

	fl.l_type = F_RDLCK;
	fl.l_whence = SEEK_SET;

	// `l_start + l_len` underflows.
	fl.l_start = -1;
	fl.l_len = INT64_MIN;
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &fl), EINVAL);

	// `l_start + l_len` overflows.
	fl.l_start = 2;
	fl.l_len = INT64_MAX;
	ASSERT_ERRNO(fcntl(fd, F_SETLK, &fl), EOVERFLOW);
}

FN_TEST(ftruncate_large)
{
	int memfd;

	memfd = ASSERT_SUCC(memfd_create("test_memfd", 0));

	// `ftruncate` can handle large expansions and shrinking.
	ASSERT_SUCC(ftruncate(memfd, ((off_t)1) << 50));
	ASSERT_SUCC(ftruncate(memfd, 0));

	ASSERT_SUCC(close(memfd));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(fd));
}
