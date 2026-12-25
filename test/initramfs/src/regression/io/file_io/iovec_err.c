// SPDX-License-Identifier: MPL-2.0

#include <stdint.h>
#include <sys/fcntl.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>

#include "../../common/test.h"

static char buf[16];
static struct iovec iov_long[UIO_MAXIOV + 2];
static struct iovec iov_inv[2];

FN_SETUP(iov)
{
	int i;

	for (i = 0; i <= UIO_MAXIOV + 1; ++i)
		iov_long[i] = (struct iovec){ .iov_base = buf,
					      .iov_len = sizeof(buf) };

	iov_inv[0] = (struct iovec){ .iov_base = buf, .iov_len = sizeof(buf) };
	iov_inv[1] = (struct iovec){ .iov_base = buf, .iov_len = -1234 };
}
END_SETUP()

FN_TEST(readv)
{
	int fd;

	fd = TEST_SUCC(open("/dev/zero", O_RDONLY));

	TEST_SUCC(readv(fd, iov_long, UIO_MAXIOV - 1));
	TEST_SUCC(readv(fd, iov_long, UIO_MAXIOV));
	TEST_ERRNO(readv(fd, iov_long, UIO_MAXIOV + 1), EINVAL);

	TEST_SUCC(readv(fd, iov_inv, 1));
	TEST_ERRNO(readv(fd, iov_inv, 2), EINVAL);

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(writev)
{
	int fd;

	fd = TEST_SUCC(open("/dev/null", O_WRONLY));

	TEST_SUCC(writev(fd, iov_long, UIO_MAXIOV - 1));
	TEST_SUCC(writev(fd, iov_long, UIO_MAXIOV));
	TEST_ERRNO(writev(fd, iov_long, UIO_MAXIOV + 1), EINVAL);

	TEST_SUCC(writev(fd, iov_inv, 1));
	TEST_ERRNO(writev(fd, iov_inv, 2), EINVAL);

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(preadv2_pwritev2_invalid_flags)
{
	const char *file_path = "/tmp/iovec_err_invalid_flags";
	int fd;

	fd = TEST_SUCC(open(file_path, O_RDWR | O_CREAT | O_TRUNC, 0600));
	TEST_ERRNO(syscall(SYS_preadv2, fd, iov_long, 1, 0, 0, 0xf0),
		   EOPNOTSUPP);
	TEST_ERRNO(syscall(SYS_pwritev2, fd, iov_long, 1, 0, 0, 0xf0),
		   EOPNOTSUPP);
	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(file_path));
}
END_TEST()

#ifndef RWF_APPEND
#define RWF_APPEND 0x10
#endif
#ifndef RWF_NOAPPEND
#define RWF_NOAPPEND 0x20
#endif

FN_TEST(pwritev2_append_overrides)
{
	const char *file_path = "/tmp/pwritev2_append_overrides";
	struct iovec iov[] = {
		{ .iov_base = "X", .iov_len = 1 },
		{ .iov_base = "Y", .iov_len = 1 },
	};
	char contents[8];
	int fd;

	fd = TEST_SUCC(open(file_path, O_RDWR | O_CREAT | O_TRUNC, 0600));
	TEST_RES(write(fd, "base", 4), _ret == 4);
	TEST_SUCC(lseek(fd, 1, SEEK_SET));
	TEST_RES(syscall(SYS_pwritev2, fd, iov, 2, 0L, 0L, RWF_APPEND),
		 _ret == 2);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == 1);
	TEST_RES(fcntl(fd, F_GETFL), !(_ret & O_APPEND));
	TEST_RES(syscall(SYS_pwritev2, fd, iov, 2, -1L, 0L, RWF_APPEND),
		 _ret == 2);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == 8);
	TEST_RES(pread(fd, contents, 8, 0),
		 _ret == 8 && !memcmp(contents, "baseXYXY", 8));
	// The caller's range is checked before an append can redirect the write.
	TEST_SUCC(lseek(fd, INT64_MAX, SEEK_SET));
	TEST_ERRNO(syscall(SYS_pwritev2, fd, iov, 1, -1L, 0L, RWF_APPEND),
		   EINVAL);
	TEST_ERRNO(syscall(SYS_pwritev2, fd, iov, 1, INT64_MAX, 0L, RWF_APPEND),
		   EINVAL);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == INT64_MAX);
	TEST_RES(lseek(fd, 0, SEEK_END), _ret == 8);
	TEST_SUCC(close(fd));

	fd = TEST_SUCC(open(file_path, O_RDWR | O_TRUNC | O_APPEND));
	TEST_RES(write(fd, "base", 4), _ret == 4);
	TEST_RES(syscall(SYS_pwritev2, fd, iov, 2, 1L, 0L, RWF_NOAPPEND),
		 _ret == 2);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == 4);
	TEST_RES(pread(fd, contents, 4, 0),
		 _ret == 4 && !memcmp(contents, "bXYe", 4));
	TEST_SUCC(lseek(fd, 0, SEEK_SET));
	TEST_RES(syscall(SYS_pwritev2, fd, iov, 2, -1L, 0L, RWF_NOAPPEND),
		 _ret == 2);
	TEST_RES(lseek(fd, 0, SEEK_CUR), _ret == 2);
	TEST_RES(fcntl(fd, F_GETFL), _ret & O_APPEND);
	TEST_RES(write(fd, "!", 1), _ret == 1);
	TEST_RES(pread(fd, contents, 5, 0),
		 _ret == 5 && !memcmp(contents, "XYYe!", 5));
	TEST_ERRNO(syscall(SYS_pwritev2, fd, iov, 2, 0L, 0L,
			   RWF_APPEND | RWF_NOAPPEND),
		   EINVAL);
	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(file_path));
}
END_TEST()

FN_TEST(sendmsg_recvmsg)
{
	int fds[2];
	struct msghdr msgh;

	TEST_SUCC(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, fds));

	memset(&msgh, 0, sizeof(msgh));
#define sendv(fd, iov, iovcnt)            \
	({                                \
		msgh.msg_iov = iov;       \
		msgh.msg_iovlen = iovcnt; \
		sendmsg(fd, &msgh, 0);    \
	})
#define recvv(fd, iov, iovcnt)            \
	({                                \
		msgh.msg_iov = iov;       \
		msgh.msg_iovlen = iovcnt; \
		recvmsg(fd, &msgh, 0);    \
	})

	TEST_SUCC(sendv(fds[0], iov_long, UIO_MAXIOV - 1));
	TEST_SUCC(sendv(fds[0], iov_long, UIO_MAXIOV));
	TEST_ERRNO(sendv(fds[0], iov_long, UIO_MAXIOV + 1), EMSGSIZE);

	TEST_SUCC(recvv(fds[1], iov_long, UIO_MAXIOV - 1));
	TEST_SUCC(recvv(fds[1], iov_long, UIO_MAXIOV));
	TEST_ERRNO(recvv(fds[1], iov_long, UIO_MAXIOV + 1), EMSGSIZE);

	TEST_SUCC(sendv(fds[0], iov_inv, 1));
	TEST_ERRNO(sendv(fds[0], iov_inv, 2), EINVAL);

	TEST_SUCC(recvv(fds[1], iov_inv, 1));
	TEST_ERRNO(recvv(fds[1], iov_inv, 2), EINVAL);

#undef sendv
#undef recvv

	TEST_SUCC(close(fds[0]));
	TEST_SUCC(close(fds[1]));
}
END_TEST()
