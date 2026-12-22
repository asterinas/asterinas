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

FN_BEFORE_ALL(iov)
{
	int i;

	for (i = 0; i <= UIO_MAXIOV + 1; ++i)
		iov_long[i] = (struct iovec){ .iov_base = buf,
					      .iov_len = sizeof(buf) };

	iov_inv[0] = (struct iovec){ .iov_base = buf, .iov_len = sizeof(buf) };
	iov_inv[1] = (struct iovec){ .iov_base = buf, .iov_len = -1234 };
}

FN_TEST(readv)
{
	int fd;

	fd = ASSERT_SUCC(open("/dev/zero", O_RDONLY));

	ASSERT_SUCC(readv(fd, iov_long, UIO_MAXIOV - 1));
	ASSERT_SUCC(readv(fd, iov_long, UIO_MAXIOV));
	ASSERT_ERRNO(readv(fd, iov_long, UIO_MAXIOV + 1), EINVAL);

	ASSERT_SUCC(readv(fd, iov_inv, 1));
	ASSERT_ERRNO(readv(fd, iov_inv, 2), EINVAL);

	ASSERT_SUCC(close(fd));
}

FN_TEST(writev)
{
	int fd;

	fd = ASSERT_SUCC(open("/dev/null", O_WRONLY));

	ASSERT_SUCC(writev(fd, iov_long, UIO_MAXIOV - 1));
	ASSERT_SUCC(writev(fd, iov_long, UIO_MAXIOV));
	ASSERT_ERRNO(writev(fd, iov_long, UIO_MAXIOV + 1), EINVAL);

	ASSERT_SUCC(writev(fd, iov_inv, 1));
	ASSERT_ERRNO(writev(fd, iov_inv, 2), EINVAL);

	ASSERT_SUCC(close(fd));
}

FN_TEST(preadv2_pwritev2_invalid_flags)
{
	const char *file_path = "/tmp/iovec_err_invalid_flags";
	int fd;

	fd = ASSERT_SUCC(open(file_path, O_RDWR | O_CREAT | O_TRUNC, 0600));
	ASSERT_ERRNO(syscall(SYS_preadv2, fd, iov_long, 1, 0, 0, 0xf0),
		     EOPNOTSUPP);
	ASSERT_ERRNO(syscall(SYS_pwritev2, fd, iov_long, 1, 0, 0, 0xf0),
		     EOPNOTSUPP);
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(file_path));
}

FN_TEST(sendmsg_recvmsg)
{
	int fds[2];
	struct msghdr msgh;

	ASSERT_SUCC(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, fds));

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

	ASSERT_SUCC(sendv(fds[0], iov_long, UIO_MAXIOV - 1));
	ASSERT_SUCC(sendv(fds[0], iov_long, UIO_MAXIOV));
	ASSERT_ERRNO(sendv(fds[0], iov_long, UIO_MAXIOV + 1), EMSGSIZE);

	ASSERT_SUCC(recvv(fds[1], iov_long, UIO_MAXIOV - 1));
	ASSERT_SUCC(recvv(fds[1], iov_long, UIO_MAXIOV));
	ASSERT_ERRNO(recvv(fds[1], iov_long, UIO_MAXIOV + 1), EMSGSIZE);

	ASSERT_SUCC(sendv(fds[0], iov_inv, 1));
	ASSERT_ERRNO(sendv(fds[0], iov_inv, 2), EINVAL);

	ASSERT_SUCC(recvv(fds[1], iov_inv, 1));
	ASSERT_ERRNO(recvv(fds[1], iov_inv, 2), EINVAL);

#undef sendv
#undef recvv

	ASSERT_SUCC(close(fds[0]));
	ASSERT_SUCC(close(fds[1]));
}
