// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <unistd.h>
#include <sys/signal.h>
#include <sys/socket.h>
#include <sys/poll.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <fcntl.h>
#include <stddef.h>

#include "../common/test.h"

#define S_PORT htons(0x1238)

struct sockaddr_in sk_addr;
struct pollfd pfd = { .events = POLLIN | POLLOUT | POLLRDHUP };
char buf[4096] = { 'a' };

int sk_listen = -1;
int sk_connect = -1;
int sk_accept = -1;

FN_TEST(poll_unconnected)
{
	sk_listen = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));

	pfd.fd = sk_listen;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT | POLLHUP));

	sk_addr.sin_family = AF_INET;
	sk_addr.sin_port = S_PORT;
	ASSERT_SUCC(inet_aton("127.0.0.1", &sk_addr.sin_addr));
	ASSERT_SUCC(
		bind(sk_listen, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT | POLLHUP));
}

FN_TEST(poll_listen)
{
	ASSERT_SUCC(listen(sk_listen, 3));

	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == 0);
}

FN_TEST(poll_connect_close)
{
	sk_connect = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	ASSERT_SUCC(connect(sk_connect, (struct sockaddr *)&sk_addr,
			    sizeof(sk_addr)));

	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));
	pfd.fd = sk_listen;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN));

	close(sk_connect);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN));

	struct sockaddr addr;
	socklen_t addrlen = sizeof(addr);
	int sk = ASSERT_SUCC(accept(sk_listen, &addr, &addrlen));
	pfd.fd = sk;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));
}

FN_TEST(poll_connect_accept)
{
	sk_connect = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	ASSERT_SUCC(connect(sk_connect, (struct sockaddr *)&sk_addr,
			    sizeof(sk_addr)));

	pfd.fd = sk_listen;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN));

	struct sockaddr addr;
	socklen_t addrlen = sizeof(addr);
	sk_accept = ASSERT_SUCC(accept(sk_listen, &addr, &addrlen));

	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));
	pfd.fd = sk_listen;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == 0);
}

FN_TEST(poll_read_write)
{
	ASSERT_SUCC(write(sk_accept, buf, 1));

	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));

	ASSERT_RES(read(sk_connect, buf, 4096), _ret == 1);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));

	ASSERT_SUCC(write(sk_connect, buf, 4096));
	ASSERT_SUCC(write(sk_connect, buf, 4096));

	// Ensure all data is transmitted.
	sleep(1);

	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));
	ASSERT_SUCC(read(sk_accept, buf, 4096));
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));
	ASSERT_SUCC(read(sk_accept, buf, 4096));
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));
}

FN_TEST(poll_shutdown_read)
{
	ASSERT_SUCC(write(sk_connect, buf, 1));

	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));

	ASSERT_SUCC(shutdown(sk_accept, SHUT_RD));
	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));

	ASSERT_SUCC(write(sk_connect, buf, 1));
	ASSERT_SUCC(read(sk_accept, buf, 4096));

	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));

	ASSERT_SUCC(shutdown(sk_connect, SHUT_RD));
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));
}

void renew_connect_and_accept()
{
	close(sk_connect);
	close(sk_accept);

	sk_connect = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	ASSERT_SUCC(connect(sk_connect, (struct sockaddr *)&sk_addr,
			    sizeof(sk_addr)));

	struct sockaddr addr;
	socklen_t addrlen = sizeof(addr);
	sk_accept = ASSERT_SUCC(accept(sk_listen, &addr, &addrlen));
}

FN_TEST(poll_shutdown_write)
{
	renew_connect_and_accept();

	ASSERT_SUCC(write(sk_connect, buf, 1));

	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));

	ASSERT_SUCC(shutdown(sk_accept, SHUT_WR));
	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));

	ASSERT_SUCC(write(sk_connect, buf, 1));
	ASSERT_SUCC(read(sk_accept, buf, 4096));

	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));

	ASSERT_SUCC(write(sk_connect, buf, 1));
	ASSERT_SUCC(read(sk_accept, buf, 4096));

	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));

	ASSERT_SUCC(shutdown(sk_connect, SHUT_WR));

	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP | POLLHUP));
	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP | POLLHUP));
}

FN_TEST(poll_shutdown_readwrite)
{
	renew_connect_and_accept();

	ASSERT_SUCC(write(sk_connect, buf, 1));

	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLIN | POLLOUT));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT));

	ASSERT_SUCC(shutdown(sk_accept, SHUT_RDWR));
	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP | POLLHUP));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));

	ASSERT_SUCC(read(sk_connect, buf, 4096));
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));

	ASSERT_SUCC(write(sk_connect, buf, 4096));

	// 1. An RST packet is generated when attempting to write to a closed socket.
	// 2. The RST packet will cause a POLLERR.
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents ==
			   (POLLIN | POLLOUT | POLLRDHUP | POLLHUP | POLLERR));
	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents ==
			   (POLLIN | POLLOUT | POLLRDHUP | POLLHUP | POLLERR));

	int err = 0;
	socklen_t errlen = sizeof(err);
	// FIXME: This socket error should be `EPIPE`, but in Asterinas it is
	// `ECONNRESET`. See the Linux implementation for details:
	// <https://github.com/torvalds/linux/blob/848e076317446f9c663771ddec142d7c2eb4cb43/net/ipv4/tcp_input.c#L4553-L4555>.
#ifdef __asterinas__
	ASSERT_RES(getsockopt(sk_accept, SOL_SOCKET, SO_ERROR, &err, &errlen),
		   errlen == sizeof(err) && err == ECONNRESET);
#else
	ASSERT_RES(getsockopt(sk_connect, SOL_SOCKET, SO_ERROR, &err, &errlen),
		   errlen == sizeof(err) && err == EPIPE);
#endif
}

FN_TEST(poll_close)
{
	renew_connect_and_accept();

	ASSERT_SUCC(write(sk_accept, buf, 1));

	close(sk_accept);
	pfd.fd = sk_connect;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP));

	ASSERT_SUCC(shutdown(sk_connect, SHUT_RDWR));
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP | POLLHUP));
}

FN_TEST(read_shutdown_read)
{
	renew_connect_and_accept();

	shutdown(sk_accept, SHUT_RD);
	pfd.fd = sk_accept;
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLRDHUP | POLLOUT));
	ASSERT_RES(read(sk_accept, buf, 4096), _ret == 0);

	ASSERT_RES(write(sk_connect, buf, 1), _ret == 1);
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLRDHUP | POLLOUT));
	ASSERT_RES(read(sk_accept, buf, 4096), _ret == 1);
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLRDHUP | POLLOUT));
	ASSERT_RES(read(sk_accept, buf, 4096), _ret == 0);
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLRDHUP | POLLOUT));
}
