// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

#ifndef POSIX_FADV_NORMAL
#define POSIX_FADV_NORMAL 0
#endif

FN_TEST(fadvise64_rejects_negative_len)
{
	int fd = TEST_SUCC(open("/dev/null", O_RDONLY));

	TEST(syscall(SYS_fadvise64, fd, (int64_t)0, (int64_t)-1,
		     POSIX_FADV_NORMAL),
	     EINVAL, _ret == -1);
	TEST(syscall(SYS_fadvise64, -1, (int64_t)0, (int64_t)-1,
		     POSIX_FADV_NORMAL),
	     EBADF, _ret == -1);
	TEST(syscall(SYS_fadvise64, fd, (int64_t)0, (int64_t)0, 99), EINVAL,
	     _ret == -1);
	TEST_SUCC(syscall(SYS_fadvise64, fd, (int64_t)0, (int64_t)0,
			  POSIX_FADV_NORMAL));

	TEST_SUCC(close(fd));
}
END_TEST()
