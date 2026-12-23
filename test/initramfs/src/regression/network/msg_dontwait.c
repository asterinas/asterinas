// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../common/test.h"

FN_TEST(recv_dontwait_on_blocking_unix_stream)
{
	// Avoid hanging forever if `MSG_DONTWAIT` is ignored by the kernel.
	TEST_SUCC(alarm(30));

	char payload[] = "abcdef";
	char buf[sizeof(payload)];
	int fds[2];

	TEST_SUCC(socketpair(AF_UNIX, SOCK_STREAM, 0, fds));

	// `MSG_DONTWAIT` callers must not block on an empty channel.
	TEST_ERRNO(recv(fds[0], buf, sizeof(buf), MSG_DONTWAIT), EAGAIN);

	// The flag must not break normal transfers.
	TEST_RES(send(fds[1], payload, sizeof(payload), 0),
		 _ret == (long)sizeof(payload));
	TEST_RES(recv(fds[0], buf, sizeof(buf), MSG_DONTWAIT),
		 _ret == (long)sizeof(payload) &&
			 memcmp(buf, payload, sizeof(payload)) == 0);

	TEST_SUCC(close(fds[0]));
	TEST_SUCC(close(fds[1]));
}
END_TEST()

FN_TEST(send_dontwait_on_full_unix_stream)
{
	// Avoid hanging forever if `MSG_DONTWAIT` is ignored by the kernel.
	TEST_SUCC(alarm(30));

	char fill_buf[4096];
	char byte = 'b';
	int fds[2];

	TEST_SUCC(socketpair(AF_UNIX, SOCK_STREAM, 0, fds));

	// Fill the peer's receive buffer.
	for (;;) {
		ssize_t ret =
			send(fds[0], fill_buf, sizeof(fill_buf), MSG_DONTWAIT);
		if (ret < 0)
			break;
	}

	TEST_ERRNO(send(fds[0], &byte, sizeof(byte), MSG_DONTWAIT), EAGAIN);

	// After the peer consumes one buffer, a send must succeed again.
	TEST_RES(recv(fds[1], fill_buf, sizeof(fill_buf), MSG_DONTWAIT),
		 _ret == (long)sizeof(fill_buf));
	TEST_RES(send(fds[0], &byte, sizeof(byte), MSG_DONTWAIT), _ret == 1);

	TEST_SUCC(close(fds[0]));
	TEST_SUCC(close(fds[1]));
}
END_TEST()
