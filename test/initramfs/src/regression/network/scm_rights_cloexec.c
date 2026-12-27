// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

// MSG_CMSG_CLOEXEC atomically sets close-on-exec on descriptors installed by
// SCM_RIGHTS. Without the flag, received descriptors must remain inheritable.
static int receive_fd(int socket_type, int flags)
{
	int sockets[2];
	int pipe_fds[2];
	char byte = 'x';

	CHECK(socketpair(AF_UNIX, socket_type, 0, sockets));
	CHECK(pipe(pipe_fds));

	struct iovec iov = {
		.iov_base = &byte,
		.iov_len = sizeof(byte),
	};
	union {
		struct cmsghdr header;
		char buffer[CMSG_SPACE(sizeof(int))];
	} control = { 0 };
	struct msghdr message = {
		.msg_iov = &iov,
		.msg_iovlen = 1,
		.msg_control = control.buffer,
		.msg_controllen = sizeof(control.buffer),
	};

	struct cmsghdr *cmsg = CMSG_FIRSTHDR(&message);
	CHECK_WITH(cmsg, _ret != NULL);
	cmsg->cmsg_level = SOL_SOCKET;
	cmsg->cmsg_type = SCM_RIGHTS;
	cmsg->cmsg_len = CMSG_LEN(sizeof(int));
	memcpy(CMSG_DATA(cmsg), &pipe_fds[0], sizeof(pipe_fds[0]));

	CHECK_WITH(sendmsg(sockets[0], &message, 0), _ret == sizeof(byte));

	memset(&control, 0, sizeof(control));
	struct msghdr received = {
		.msg_iov = &iov,
		.msg_iovlen = 1,
		.msg_control = control.buffer,
		.msg_controllen = sizeof(control.buffer),
	};
	CHECK_WITH(recvmsg(sockets[1], &received, flags), _ret == sizeof(byte));
	CHECK_WITH(received.msg_flags & MSG_CTRUNC, _ret == 0);

	cmsg = CMSG_FIRSTHDR(&received);
	CHECK_WITH(cmsg, _ret != NULL && _ret->cmsg_level == SOL_SOCKET &&
				 _ret->cmsg_type == SCM_RIGHTS &&
				 _ret->cmsg_len == CMSG_LEN(sizeof(int)));

	int received_fd;
	memcpy(&received_fd, CMSG_DATA(cmsg), sizeof(received_fd));

	CHECK(close(pipe_fds[0]));
	CHECK(close(pipe_fds[1]));
	CHECK(close(sockets[0]));
	CHECK(close(sockets[1]));

	return received_fd;
}

FN_TEST(scm_rights_without_cmsg_cloexec)
{
	int types[] = { SOCK_STREAM, SOCK_DGRAM };

	for (size_t index = 0; index < sizeof(types) / sizeof(types[0]);
	     index++) {
		int fd = receive_fd(types[index], 0);
		int fd_flags = TEST_SUCC(fcntl(fd, F_GETFD));

		TEST_RES(fd_flags & FD_CLOEXEC, _ret == 0);
		TEST_SUCC(close(fd));
	}
}
END_TEST()

FN_TEST(scm_rights_with_cmsg_cloexec)
{
	int types[] = { SOCK_STREAM, SOCK_DGRAM };

	for (size_t index = 0; index < sizeof(types) / sizeof(types[0]);
	     index++) {
		int fd = receive_fd(types[index], MSG_CMSG_CLOEXEC);
		int fd_flags = TEST_SUCC(fcntl(fd, F_GETFD));

		TEST_RES(fd_flags & FD_CLOEXEC, _ret != 0);
		TEST_SUCC(close(fd));
	}
}
END_TEST()
