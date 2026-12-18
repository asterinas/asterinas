// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <linux/memfd.h>
#include <sys/ioctl.h>
#include <linux/fs.h>

#include "../../common/test.h"

char memfd_path[64];

FN_BEFORE_ALL(create)
{
	int fd = ASSERT_SUCC(memfd_create("test_memfd", MFD_ALLOW_SEALING));
	ASSERT_SUCC(ftruncate(fd, 4096));
	ASSERT_RES(snprintf(memfd_path, sizeof(memfd_path), "/proc/self/fd/%d",
			    fd),
		   _ret > 0 && _ret < sizeof(memfd_path));
}

FN_TEST(path)
{
	int fd = ASSERT_SUCC(open(memfd_path, O_PATH | O_RDWR));
	char buf[10];

	ASSERT_RES(fcntl(fd, F_GETFL), (_ret & O_ACCMODE) == O_RDONLY);

	ASSERT_ERRNO(fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL), EBADF);
	ASSERT_ERRNO(fcntl(fd, F_GET_SEALS), EBADF);
	ASSERT_ERRNO(read(fd, buf, sizeof(buf)), EBADF);
	ASSERT_ERRNO(write(fd, buf, sizeof(buf)), EBADF);
	ASSERT_ERRNO(ftruncate(fd, 0), EBADF);
	ASSERT_ERRNO(lseek(fd, 0, SEEK_SET), EBADF);
	ASSERT_ERRNO(fallocate(fd, 0, 0, 100), EBADF);
	ASSERT_ERRNO(ioctl(fd, TCGETS), EBADF);
	errno = 0;
	ASSERT(mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0) == MAP_FAILED &&
	       errno == EBADF);

	ASSERT_SUCC(close(fd));
}

FN_TEST(readonly)
{
	int fd = ASSERT_SUCC(open(memfd_path, O_RDONLY));
	char buf[10];

	ASSERT_ERRNO(fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL), EPERM);
	ASSERT_RES(fcntl(fd, F_GET_SEALS), _ret == 0);
	ASSERT_SUCC(read(fd, buf, sizeof(buf)));
	ASSERT_ERRNO(write(fd, buf, sizeof(buf)), EBADF);
	ASSERT_ERRNO(ftruncate(fd, 0), EINVAL);
	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_ERRNO(fallocate(fd, 0, 0, 100), EBADF);
	ASSERT_ERRNO(ioctl(fd, TCGETS), ENOTTY);
	ASSERT(mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0) != MAP_FAILED);

	ASSERT_SUCC(close(fd));
}

FN_TEST(writeonly)
{
	int fd = ASSERT_SUCC(open(memfd_path, O_WRONLY));
	char buf[10];

	ASSERT_SUCC(fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL));
	ASSERT_RES(fcntl(fd, F_GET_SEALS), _ret == F_SEAL_SEAL);
	ASSERT_ERRNO(read(fd, buf, sizeof(buf)), EBADF);
	ASSERT_SUCC(write(fd, buf, sizeof(buf)));
	ASSERT_SUCC(ftruncate(fd, 0));
	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_SUCC(fallocate(fd, 0, 0, 100));
	ASSERT_ERRNO(ioctl(fd, TCGETS), ENOTTY);
	errno = 0;
	ASSERT(mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0) == MAP_FAILED &&
	       errno == EACCES);

	ASSERT_SUCC(close(fd));
}
