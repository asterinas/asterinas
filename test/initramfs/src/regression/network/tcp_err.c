// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <unistd.h>
#include <sys/signal.h>
#include <sys/socket.h>
#include <sys/poll.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <fcntl.h>

#include "../common/test.h"

static struct sockaddr_in sk_addr;

#define C_PORT htons(0x1234)
#define S_PORT htons(0x1235)

static int sk_unbound;
static int sk_bound;
static int sk_listen;
static int sk_connected;
static int sk_accepted;

FN_BEFORE_ALL(setup)
{
	signal(SIGPIPE, SIG_IGN);

	sk_addr.sin_family = AF_INET;
	sk_addr.sin_port = htons(8080);
	ASSERT_SUCC(inet_aton("127.0.0.1", &sk_addr.sin_addr));

	sk_unbound =
		ASSERT_SUCC(socket(PF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));

	sk_bound = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));
	sk_addr.sin_port = C_PORT;
	ASSERT_SUCC(
		bind(sk_bound, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	sk_listen =
		ASSERT_SUCC(socket(PF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));
	sk_addr.sin_port = S_PORT;
	ASSERT_SUCC(
		bind(sk_listen, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));
	ASSERT_SUCC(listen(sk_listen, 2));

	sk_connected =
		ASSERT_SUCC(socket(PF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));
	sk_addr.sin_port = S_PORT;
	ASSERT_RES(connect(sk_connected, (struct sockaddr *)&sk_addr,
			   sizeof(sk_addr)),
		   _ret < 0 && errno == EINPROGRESS);

	struct sockaddr addr;
	socklen_t addrlen = sizeof(addr);
	struct pollfd pfd = { .fd = sk_listen, .events = POLLIN };
	ASSERT_RES(poll(&pfd, 1, 1000),
		   _ret >= 0 && ((pfd.revents & (POLLIN | POLLOUT)) & POLLIN));
	sk_accepted = ASSERT_SUCC(accept(sk_listen, &addr, &addrlen));
}

FN_TEST(getsockname)
{
	struct sockaddr_in saddr = { .sin_port = 0xbeef };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = 0;

	ASSERT_RES(getsockname(sk_unbound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == 0xbeef);

	ASSERT_RES(getsockname(sk_unbound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == 0);

	ASSERT_RES(getsockname(sk_bound, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == C_PORT);

	ASSERT_RES(getsockname(sk_listen, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == S_PORT);

	ASSERT_RES(getsockname(sk_connected, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port != S_PORT);

	ASSERT_RES(getsockname(sk_accepted, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == S_PORT);
}

FN_TEST(getpeername)
{
	struct sockaddr_in saddr = { .sin_port = 0xbeef };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);

	ASSERT_ERRNO(getpeername(sk_unbound, psaddr, &addrlen), ENOTCONN);

	ASSERT_ERRNO(getpeername(sk_bound, psaddr, &addrlen), ENOTCONN);

	ASSERT_ERRNO(getpeername(sk_listen, psaddr, &addrlen), ENOTCONN);

	ASSERT_RES(getpeername(sk_connected, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == S_PORT);

	ASSERT_RES(getpeername(sk_accepted, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port != S_PORT);
}

FN_TEST(peername_is_peer_sockname)
{
	struct sockaddr_in saddr = { .sin_port = 0xbeef };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);
	int em_port;

	ASSERT_RES(getsockname(sk_connected, psaddr, &addrlen),
		   addrlen == sizeof(saddr));
	em_port = saddr.sin_port;

	ASSERT_RES(getpeername(sk_accepted, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == em_port);
}

FN_TEST(send)
{
	char buf[1] = { 'z' };

	ASSERT_ERRNO(send(sk_unbound, buf, 1, 0), EPIPE);
	ASSERT_ERRNO(send(sk_unbound, buf, 0, 0), EPIPE);
	ASSERT_ERRNO(write(sk_unbound, buf, 1), EPIPE);
	ASSERT_ERRNO(write(sk_unbound, buf, 0), EPIPE);

	ASSERT_ERRNO(send(sk_bound, buf, 1, 0), EPIPE);
	ASSERT_ERRNO(send(sk_bound, buf, 0, 0), EPIPE);
	ASSERT_ERRNO(write(sk_bound, buf, 1), EPIPE);
	ASSERT_ERRNO(write(sk_bound, buf, 0), EPIPE);

	ASSERT_ERRNO(send(sk_listen, buf, 1, 0), EPIPE);
	ASSERT_ERRNO(send(sk_listen, buf, 0, 0), EPIPE);
	ASSERT_ERRNO(write(sk_listen, buf, 1), EPIPE);
	ASSERT_ERRNO(write(sk_listen, buf, 0), EPIPE);
}

FN_TEST(recv)
{
	char buf[1] = { 'z' };

	ASSERT_ERRNO(recv(sk_unbound, buf, 1, 0), ENOTCONN);
	ASSERT_ERRNO(recv(sk_unbound, buf, 0, 0), ENOTCONN);
	ASSERT_ERRNO(read(sk_unbound, buf, 1), ENOTCONN);
	ASSERT_SUCC(read(sk_unbound, buf, 0));

	ASSERT_ERRNO(recv(sk_bound, buf, 1, 0), ENOTCONN);
	ASSERT_ERRNO(recv(sk_bound, buf, 0, 0), ENOTCONN);
	ASSERT_ERRNO(read(sk_bound, buf, 1), ENOTCONN);
	ASSERT_SUCC(read(sk_bound, buf, 0));

	ASSERT_ERRNO(recv(sk_listen, buf, 1, 0), ENOTCONN);
	ASSERT_ERRNO(recv(sk_listen, buf, 0, 0), ENOTCONN);
	ASSERT_ERRNO(read(sk_listen, buf, 1), ENOTCONN);
	ASSERT_SUCC(read(sk_listen, buf, 0));

	ASSERT_ERRNO(recv(sk_connected, buf, 1, 0), EAGAIN);
	ASSERT_ERRNO(recv(sk_connected, buf, 0, 0), EAGAIN);
	ASSERT_ERRNO(read(sk_connected, buf, 1), EAGAIN);
	ASSERT_SUCC(read(sk_connected, buf, 0));
}

FN_TEST(send_and_recv)
{
	char buf[1];

	buf[0] = 'a';
	ASSERT_RES(send(sk_connected, buf, 1, 0), _ret == 1);

	buf[0] = 'b';
	sk_addr.sin_port = 0xbeef;
	ASSERT_RES(sendto(sk_accepted, buf, 1, 0, (struct sockaddr *)&sk_addr,
			  sizeof(sk_addr)),
		   _ret == 1);

	ASSERT_RES(recv(sk_accepted, buf, 1, 0), buf[0] == 'a');

	ASSERT_RES(recv(sk_connected, buf, 1, 0), buf[0] == 'b');

	ASSERT_ERRNO(recv(sk_connected, buf, 1, 0), EAGAIN);
}

FN_TEST(bind)
{
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	ASSERT_ERRNO(bind(sk_unbound, psaddr, addrlen - 1), EINVAL);

	ASSERT_ERRNO(bind(sk_bound, psaddr, addrlen), EINVAL);

	ASSERT_ERRNO(bind(sk_listen, psaddr, addrlen), EINVAL);

	ASSERT_ERRNO(bind(sk_connected, psaddr, addrlen), EINVAL);

	ASSERT_ERRNO(bind(sk_accepted, psaddr, addrlen), EINVAL);
}

FN_TEST(bind_reuseaddr)
{
	sk_addr.sin_port = htons(8081);
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	int disable = 0;
	int enable = 1;
	int sk1 = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));
	int sk2 = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));

	ASSERT_SUCC(bind(sk1, psaddr, addrlen));

	ASSERT_ERRNO(bind(sk2, psaddr, addrlen), EADDRINUSE);

	ASSERT_SUCC(setsockopt(sk1, SOL_SOCKET, SO_REUSEADDR, &disable,
			       sizeof(disable)));
	ASSERT_SUCC(setsockopt(sk2, SOL_SOCKET, SO_REUSEADDR, &enable,
			       sizeof(enable)));
	// FIXME: The test will fail in Asterinas since it doesn't check
	// if the previous socket was bound with `SO_REUSEADDR`.
#ifndef __asterinas__
	ASSERT_ERRNO(bind(sk2, psaddr, addrlen), EADDRINUSE);
#endif

	ASSERT_SUCC(setsockopt(sk1, SOL_SOCKET, SO_REUSEADDR, &enable,
			       sizeof(enable)));
	ASSERT_SUCC(setsockopt(sk2, SOL_SOCKET, SO_REUSEADDR, &disable,
			       sizeof(disable)));
	ASSERT_ERRNO(bind(sk2, psaddr, addrlen), EADDRINUSE);

	ASSERT_SUCC(setsockopt(sk1, SOL_SOCKET, SO_REUSEADDR, &enable,
			       sizeof(enable)));
	ASSERT_SUCC(setsockopt(sk2, SOL_SOCKET, SO_REUSEADDR, &enable,
			       sizeof(enable)));
	ASSERT_SUCC(bind(sk2, psaddr, addrlen));

	ASSERT_SUCC(close(sk1));
	ASSERT_SUCC(close(sk2));
}

FN_TEST(listen)
{
	// The second `listen` does nothing but succeed.
	// TODO: Will it update the backlog?
	ASSERT_SUCC(listen(sk_listen, 2));

	ASSERT_ERRNO(listen(sk_connected, 2), EINVAL);

	ASSERT_ERRNO(listen(sk_accepted, 2), EINVAL);
}

FN_TEST(accept)
{
	struct sockaddr_in saddr;
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);

	ASSERT_ERRNO(accept(sk_unbound, psaddr, &addrlen), EINVAL);

	ASSERT_ERRNO(accept(sk_bound, psaddr, &addrlen), EINVAL);

	ASSERT_ERRNO(accept(sk_listen, psaddr, &addrlen), EAGAIN);

	ASSERT_ERRNO(accept(sk_connected, psaddr, &addrlen), EINVAL);

	ASSERT_ERRNO(accept(sk_accepted, psaddr, &addrlen), EINVAL);
}

FN_TEST(accept4_invalid_flags)
{
	ASSERT_ERRNO(accept4(sk_listen, NULL, NULL, 0x1), EINVAL);
	ASSERT_ERRNO(accept4(sk_listen, NULL, NULL,
			     ~(SOCK_CLOEXEC | SOCK_NONBLOCK)),
		     EINVAL);
}

FN_TEST(poll)
{
	struct pollfd pfd = { .events = POLLIN | POLLOUT };

	pfd.fd = sk_unbound;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);

	pfd.fd = sk_bound;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);

	pfd.fd = sk_listen;
	ASSERT_RES(poll(&pfd, 1, 0), (pfd.revents & (POLLIN | POLLOUT)) == 0);

	pfd.fd = sk_connected;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);

	pfd.fd = sk_accepted;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);
}

FN_TEST(connect)
{
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	ASSERT_ERRNO(connect(sk_listen, psaddr, addrlen), EISCONN);

	ASSERT_ERRNO(connect(sk_connected, psaddr, addrlen), 0);

	ASSERT_ERRNO(connect(sk_connected, psaddr, addrlen), EISCONN);

	ASSERT_ERRNO(connect(sk_accepted, psaddr, addrlen), EISCONN);
}

FN_TEST(connect_multicast)
{
	struct sockaddr_in addr = {
		.sin_family = AF_INET,
		.sin_port = S_PORT,
		.sin_addr = { .s_addr = htonl(INADDR_ALLHOSTS_GROUP) },
	};
	int sock = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0));
	ASSERT_ERRNO(connect(sock, (struct sockaddr *)&addr, sizeof(addr)),
		     ENETUNREACH);
	ASSERT_SUCC(close(sock));
}

FN_TEST(async_connect)
{
	struct pollfd pfd = { .fd = sk_bound, .events = POLLOUT };
	int err;
	socklen_t errlen;

	sk_addr.sin_port = 0xbeef;

#define ASYNC_CONNECT                                               \
	ASSERT_ERRNO(connect(sk_bound, (struct sockaddr *)&sk_addr, \
			     sizeof(sk_addr)),                      \
		     EINPROGRESS);                                  \
	ASSERT_RES(poll(&pfd, 1, 60),                               \
		   pfd.revents == (POLLOUT | POLLHUP | POLLERR));

	ASYNC_CONNECT;

	// `getpeername` will fail with `ENOTCONN` even before the second `connect`.
	errlen = sizeof(sk_addr);
	ASSERT_ERRNO(getpeername(sk_bound, (struct sockaddr *)&sk_addr,
				 &errlen),
		     ENOTCONN);

	// The second `connect` will fail with `ECONNREFUSED`.
	ASSERT_ERRNO(connect(sk_bound, (struct sockaddr *)&sk_addr,
			     sizeof(sk_addr)),
		     ECONNREFUSED);

	ASYNC_CONNECT;

	// Reading the socket error will cause it to be cleared
	errlen = sizeof(err);
	ASSERT_RES(getsockopt(sk_bound, SOL_SOCKET, SO_ERROR, &err, &errlen),
		   errlen == sizeof(err) && err == ECONNREFUSED);
	ASSERT_RES(getsockopt(sk_bound, SOL_SOCKET, SO_ERROR, &err, &errlen),
		   errlen == sizeof(err) && err == 0);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (POLLOUT | POLLHUP));

	// `listen` won't succeed until the second `connect`.
	ASSERT_ERRNO(listen(sk_bound, 10), EINVAL);

	// The second `connect` will fail with `ECONNABORTED` if the socket
	// error is cleared.
	ASSERT_ERRNO(connect(sk_bound, (struct sockaddr *)&sk_addr,
			     sizeof(sk_addr)),
		     ECONNABORTED);

	ASYNC_CONNECT;

	// Testing `send` behavior before and after the second `connect`.
	ASSERT_ERRNO(send(sk_bound, &err, 0, 0), ECONNREFUSED);
	ASSERT_ERRNO(send(sk_bound, &err, 0, 0), EPIPE);
	ASSERT_ERRNO(connect(sk_bound, (struct sockaddr *)&sk_addr,
			     sizeof(sk_addr)),
		     ECONNABORTED);
	ASSERT_ERRNO(send(sk_bound, &err, 0, 0), EPIPE);

	ASYNC_CONNECT;

	// Testing `recv` behavior before and after the second `connect`.
	ASSERT_ERRNO(recv(sk_bound, &err, 0, 0), ECONNREFUSED);
	ASSERT_RES(recv(sk_bound, &err, 0, 0), _ret == 0);
	ASSERT_ERRNO(connect(sk_bound, (struct sockaddr *)&sk_addr,
			     sizeof(sk_addr)),
		     ECONNABORTED);
	ASSERT_ERRNO(recv(sk_bound, &err, 0, 0), ENOTCONN);

#undef ASYNC_CONNECT
}

FN_TEST(sendmsg_and_recvmsg)
{
	struct msghdr msg = { 0 };
	struct iovec iov[2];
	char *message = "Message:";
	char *message2 = "Hello";
	iov[0].iov_base = message;
	iov[0].iov_len = strlen(message);
	iov[1].iov_base = message2;
	iov[1].iov_len = strlen(message2);
	msg.msg_iov = iov;
	msg.msg_iovlen = 2;

	// TEST CASE 1: Send one message and recv one message

	ASSERT_RES(sendmsg(sk_connected, &msg, 0),
		   _ret == strlen(message) + strlen(message2));

#define BUFFER_SIZE 50
	char concatenated[BUFFER_SIZE] = { 0 };
	strcat(concatenated, message);
	strcat(concatenated, message2);

	char buffer[BUFFER_SIZE] = { 0 };
	iov[0].iov_base = buffer;
	iov[0].iov_len = BUFFER_SIZE;
	msg.msg_iovlen = 1;

	ASSERT_RES(recvmsg(sk_accepted, &msg, 0),
		   _ret == strlen(concatenated) &&
			   strcmp(buffer, concatenated) == 0);

	// TEST CASE 2: Send two message and receive two message

	iov[0].iov_base = message;
	iov[0].iov_len = strlen(message);
	msg.msg_iovlen = 1;
	ASSERT_RES(sendmsg(sk_accepted, &msg, 0), _ret == strlen(message));
	ASSERT_RES(sendmsg(sk_accepted, &msg, 0), _ret == strlen(message));

	char first_buffer[BUFFER_SIZE] = { 0 };
	char second_buffer[BUFFER_SIZE] = { 0 };
	iov[0].iov_base = first_buffer;
	iov[0].iov_len = BUFFER_SIZE;
	iov[1].iov_base = second_buffer;
	iov[1].iov_len = BUFFER_SIZE;
	msg.msg_iovlen = 2;

	// Ensure two messages are prepared for receiving
	sleep(1);

	ASSERT_RES(recvmsg(sk_connected, &msg, 0), _ret == strlen(message) * 2);

	// TEST CASE 3: Send via a partially bad send buffer

	char *good_buffer = "abc";
	char *bad_buffer = (char *)1;
	iov[0].iov_base = good_buffer;
	iov[0].iov_len = strlen(good_buffer);
	iov[1].iov_base = bad_buffer;
	iov[1].iov_len = 1;
	msg.msg_iov = iov;
	msg.msg_iovlen = 2;

	char recv_buffer[4096] = { 0 };
	/*
	 * FIXME: Linux TCP reports `EFAULT` if a copy fault occurs before
	 * completing the first SKB touched by the call. Later faults may return
	 * a short count at SKB granularity. Asterinas has no SKBs, so it reports
	 * byte-granular progress instead.
	 *
	 * Reference:
	 * <https://elixir.bootlin.com/linux/v7.0/source/net/ipv4/tcp.c#L1328-L1329>
	 * <https://elixir.bootlin.com/linux/v7.0/source/net/ipv4/tcp.c#L1441-L1442>
	 */
#ifdef __asterinas__
	/*
	 * The good bytes are queued in the TCP stream and must be drained
	 * before the next case.
	 */
	ASSERT_RES(sendmsg(sk_accepted, &msg, 0), _ret == strlen(good_buffer));

	sleep(1);

	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = sizeof(recv_buffer);
	msg.msg_iovlen = 1;
	ASSERT_RES(recvmsg(sk_connected, &msg, 0),
		   _ret == strlen(good_buffer) &&
			   memcmp(recv_buffer, good_buffer,
				  strlen(good_buffer)) == 0);
#else
	ASSERT_ERRNO(sendmsg(sk_accepted, &msg, 0), EFAULT);
#endif

	// TEST CASE 4: Receive via a partially bad receive buffer

	iov[0].iov_base = good_buffer;
	iov[0].iov_len = strlen(good_buffer);
	msg.msg_iov = iov;
	msg.msg_iovlen = 1;

	ASSERT_RES(sendmsg(sk_accepted, &msg, 0), _ret == strlen(good_buffer));

	sleep(1);

	memset(recv_buffer, 0, sizeof(recv_buffer));
	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = 1;
	ASSERT_RES(recvmsg(sk_connected, &msg, 0), _ret == 1);

	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = 1;
	iov[1].iov_base = (char *)1;
	iov[1].iov_len = 1;
	msg.msg_iovlen = 2;

	/* FIXME: Refer to the above FIXME regarding sending with a bad buffer. */
#ifdef __asterinas__
	/*
	 * The bytes copied are consumed from the TCP stream, so only the
	 * remaining bytes are left for the next receive.
	 */
	ASSERT_RES(recvmsg(sk_connected, &msg, 0),
		   _ret == 1 && recv_buffer[0] == good_buffer[1]);

	memset(recv_buffer, 0, sizeof(recv_buffer));
	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = sizeof(recv_buffer);
	msg.msg_iovlen = 1;
	ASSERT_RES(recvmsg(sk_connected, &msg, 0),
		   _ret == strlen(good_buffer) - 2 &&
			   memcmp(recv_buffer, good_buffer + 2,
				  strlen(good_buffer) - 2) == 0);
#else
	ASSERT_ERRNO(recvmsg(sk_connected, &msg, 0), EFAULT);

	memset(recv_buffer, 0, sizeof(recv_buffer));
	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = sizeof(recv_buffer);
	msg.msg_iovlen = 1;
	ASSERT_RES(recvmsg(sk_connected, &msg, 0),
		   _ret == strlen(good_buffer) - 1 &&
			   memcmp(recv_buffer, good_buffer + 1,
				  strlen(good_buffer) - 1) == 0);
#endif

	// TEST CASE 5: Send a large buffer

	int big_buffer_size = 1000000;
	char *big_buffer = (char *)calloc(0, big_buffer_size);
	iov[0].iov_base = big_buffer;
	iov[0].iov_len = big_buffer_size;
	msg.msg_iovlen = 2;

	int sndbuf = 0;
	socklen_t optlen = sizeof(sndbuf);
	ASSERT_SUCC(getsockopt(sk_accepted, SOL_SOCKET, SO_SNDBUF, &sndbuf,
			       &optlen));
	ASSERT_RES(sendmsg(sk_accepted, &msg, 0), _ret <= sndbuf);
}

FN_TEST(self_connect)
{
	int sk;
	char buf[5];

	sk = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));

	sk_addr.sin_port = htons(8888);
	ASSERT_SUCC(bind(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));
	ASSERT_SUCC(connect(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	ASSERT_RES(write(sk, "hello", 5), _ret == 5);
	ASSERT_RES(read(sk, buf, 5), _ret == 5 && memcmp(buf, "hello", 5) == 0);

	ASSERT_SUCC(close(sk));
}

FN_TEST(listen_at_the_same_address)
{
	int sk_listen1;
	int sk_listen2;

	sk_listen1 = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	sk_listen2 = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));

	int reuse_option = 1;
	ASSERT_SUCC(setsockopt(sk_listen1, SOL_SOCKET, SO_REUSEADDR,
			       &reuse_option, sizeof(reuse_option)));
	ASSERT_SUCC(setsockopt(sk_listen2, SOL_SOCKET, SO_REUSEADDR,
			       &reuse_option, sizeof(reuse_option)));

	sk_addr.sin_port = htons(8889);
	ASSERT_SUCC(
		bind(sk_listen1, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));
	ASSERT_SUCC(
		bind(sk_listen2, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	ASSERT_SUCC(listen(sk_listen1, 3));
	ASSERT_ERRNO(listen(sk_listen2, 3), EADDRINUSE);

	ASSERT_SUCC(close(sk_listen1));
	ASSERT_SUCC(close(sk_listen2));
}

void set_nonblocking(int sockfd)
{
	int flags = ASSERT_SUCC(fcntl(sockfd, F_GETFL, 0));
	ASSERT_SUCC(fcntl(sockfd, F_SETFL, flags | O_NONBLOCK));
}

FN_TEST(bind_and_connect_same_address)
{
	int sk_listen;
	int sk_connect1;
	int sk_connect2;

	sk_listen = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	sk_connect1 = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	sk_connect2 = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));

	int reuse_option = 1;
	ASSERT_SUCC(setsockopt(sk_connect1, SOL_SOCKET, SO_REUSEADDR,
			       &reuse_option, sizeof(reuse_option)));
	ASSERT_SUCC(setsockopt(sk_connect2, SOL_SOCKET, SO_REUSEADDR,
			       &reuse_option, sizeof(reuse_option)));

	int listen_port = 8890;
	int connect_port = 8891;
	sk_addr.sin_port = htons(listen_port);
	ASSERT_SUCC(
		bind(sk_listen, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));
	sk_addr.sin_port = htons(connect_port);
	ASSERT_SUCC(bind(sk_connect1, (struct sockaddr *)&sk_addr,
			 sizeof(sk_addr)));
	ASSERT_SUCC(bind(sk_connect2, (struct sockaddr *)&sk_addr,
			 sizeof(sk_addr)));

	ASSERT_SUCC(listen(sk_listen, 3));

	// For blocking sockets, conflict addresses result in `EADDRNOTAVAIL`.
	sk_addr.sin_port = htons(listen_port);
	ASSERT_SUCC(connect(sk_connect1, (struct sockaddr *)&sk_addr,
			    sizeof(sk_addr)));
	ASSERT_ERRNO(connect(sk_connect2, (struct sockaddr *)&sk_addr,
			     sizeof(sk_addr)),
		     EADDRNOTAVAIL);

	// For non-blocking sockets, conflict addresses also result in `EADDRNOTAVAIL`.
	// (`EINPROGRESS` should _not_ be returned in this case.)
	set_nonblocking(sk_connect2);
	ASSERT_ERRNO(connect(sk_connect2, (struct sockaddr *)&sk_addr,
			     sizeof(sk_addr)),
		     EADDRNOTAVAIL);

	ASSERT_SUCC(close(sk_listen));
	ASSERT_SUCC(close(sk_connect1));
	ASSERT_SUCC(close(sk_connect2));
}

#define SETUP_CONN                                                   \
	sk_addr.sin_port = S_PORT;                                   \
                                                                     \
	sk_connect = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));   \
	pfd.fd = sk_connect;                                         \
	ASSERT_SUCC(connect(sk_connect, (struct sockaddr *)&sk_addr, \
			    sizeof(sk_addr)));                       \
                                                                     \
	len = sizeof(sk_addr);                                       \
	sk_accept = ASSERT_SUCC(                                     \
		accept(sk_listen, (struct sockaddr *)&sk_addr, &len));

FN_TEST(shutdown_shutdown)
{
	int sk_accept;
	int sk_connect;
	socklen_t len;
	struct pollfd pfd __attribute__((unused));

	SETUP_CONN;

	// Test 1: Perform `shutdown` multiple times
	ASSERT_SUCC(shutdown(sk_accept, SHUT_RDWR));
	ASSERT_SUCC(shutdown(sk_accept, SHUT_RDWR));

	// Test 2: Perform `shutdown` after the connection is closed
	ASSERT_SUCC(shutdown(sk_connect, SHUT_RDWR));
	ASSERT_ERRNO(shutdown(sk_connect, SHUT_RD), ENOTCONN);
	ASSERT_ERRNO(shutdown(sk_connect, SHUT_WR), ENOTCONN);
	ASSERT_ERRNO(shutdown(sk_accept, SHUT_RD), ENOTCONN);
	ASSERT_ERRNO(shutdown(sk_accept, SHUT_WR), ENOTCONN);

	ASSERT_SUCC(close(sk_accept));
	ASSERT_SUCC(close(sk_connect));
}

FN_TEST(connreset)
{
	int sk_accept;
	int sk_connect;
	struct linger lin = { .l_onoff = 1, .l_linger = 0 };
	struct pollfd pfd = { .events = POLLIN | POLLOUT };
	char buf[6] = "hello";
	int err;
	socklen_t len;

#define RESET_CONN                                                     \
	ASSERT_SUCC(setsockopt(sk_accept, SOL_SOCKET, SO_LINGER, &lin, \
			       sizeof(lin)));                          \
	ASSERT_SUCC(close(sk_accept));

#define EV_ERR (POLLIN | POLLOUT | POLLHUP | POLLERR)
#define EV_NO_ERR (POLLIN | POLLOUT | POLLHUP)

	// Test 1: `recv` should fail with `ECONNRESET`

	SETUP_CONN;
	RESET_CONN;

	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == EV_ERR);
	ASSERT_ERRNO(recv(sk_connect, buf, 0, 0), ECONNRESET);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == EV_NO_ERR);

	ASSERT_RES(recv(sk_connect, buf, 0, 0), _ret == 0);
	ASSERT_SUCC(close(sk_connect));

	// Test 2: `send` should fail with `ECONNRESET`

	SETUP_CONN;
	RESET_CONN;

	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == EV_ERR);
	ASSERT_ERRNO(send(sk_connect, buf, 0, 0), ECONNRESET);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == EV_NO_ERR);

	ASSERT_ERRNO(send(sk_connect, buf, 0, 0), EPIPE);
	ASSERT_SUCC(close(sk_connect));

	// Test 3: `recv` should drain the buffer, then fail with `ECONNRESET`

	SETUP_CONN;
	ASSERT_RES(send(sk_accept, buf, sizeof(buf), 0), _ret == sizeof(buf));
	RESET_CONN;

	ASSERT_RES(recv(sk_connect, buf, 4, 0),
		   _ret == 4 && memcmp(buf, "hell", 4) == 0);
	ASSERT_RES(recv(sk_connect, buf, sizeof(buf), 0),
		   _ret == 2 && memcmp(buf, "o", 2) == 0);
	ASSERT_ERRNO(recv(sk_connect, buf, sizeof(buf), 0), ECONNRESET);

	ASSERT_RES(recv(sk_connect, buf, 0, 0), _ret == 0);
	ASSERT_SUCC(close(sk_connect));

	// Test 3: `getsockopt(SO_ERROR)` should report `ECONNRESET`

	SETUP_CONN;
	RESET_CONN;

	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == EV_ERR);
	len = sizeof(err);
	ASSERT_RES(getsockopt(sk_connect, SOL_SOCKET, SO_ERROR, &err, &len),
		   len == sizeof(err) && err == ECONNRESET);
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == EV_NO_ERR);

	ASSERT_RES(getsockopt(sk_connect, SOL_SOCKET, SO_ERROR, &err, &len),
		   len == sizeof(err) && err == 0);
	ASSERT_SUCC(close(sk_connect));

#undef EV_ERR
#undef EV_NO_ERR

#undef RESET_CONN
}

#undef SETUP_CONN

FN_TEST(listen_close)
{
	int sk_listen;
	int sk_connect;

	sk_addr.sin_port = htons(0x4321);

	sk_listen = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	ASSERT_SUCC(
		bind(sk_listen, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));
	ASSERT_SUCC(listen(sk_listen, 10));

	sk_connect = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	ASSERT_SUCC(connect(sk_connect, (struct sockaddr *)&sk_addr,
			    sizeof(sk_addr)));

	// Test: `close(sk_listen)` will reset all connections in the backlog
	ASSERT_SUCC(close(sk_listen));
	ASSERT_ERRNO(send(sk_connect, &sk_connect, sizeof(sk_connect), 0),
		     ECONNRESET);

	ASSERT_SUCC(close(sk_connect));
}

FN_TEST(connect_ipv4_unspecified)
{
	const in_port_t listener_port = htons(0x2345);
	const in_port_t bound_client_port = htons(0x2346);
	struct sockaddr_in listener_addr = {
		.sin_family = AF_INET,
		.sin_port = listener_port,
		.sin_addr.s_addr = htonl(INADDR_LOOPBACK),
	};
	struct sockaddr_in remote_addr = {
		.sin_family = AF_INET,
		.sin_port = listener_port,
		.sin_addr.s_addr = htonl(INADDR_ANY),
	};
	int listener = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM, 0));

	ASSERT_SUCC(bind(listener, (struct sockaddr *)&listener_addr,
			 sizeof(listener_addr)));
	ASSERT_SUCC(listen(listener, 2));

	for (int is_bound = 0; is_bound < 2; is_bound++) {
		int client = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM, 0));
		struct sockaddr_in local_addr;
		struct sockaddr_in peer_addr;
		socklen_t addrlen;

		if (is_bound) {
			struct sockaddr_in bind_addr = {
				.sin_family = AF_INET,
				.sin_port = bound_client_port,
				.sin_addr.s_addr = htonl(INADDR_LOOPBACK),
			};
			ASSERT_SUCC(bind(client, (struct sockaddr *)&bind_addr,
					 sizeof(bind_addr)));
		}

		ASSERT_SUCC(connect(client, (struct sockaddr *)&remote_addr,
				    sizeof(remote_addr)));

		addrlen = sizeof(local_addr);
		ASSERT_RES(getsockname(client, (struct sockaddr *)&local_addr,
				       &addrlen),
			   addrlen == sizeof(local_addr) &&
				   local_addr.sin_addr.s_addr ==
					   htonl(INADDR_LOOPBACK) &&
				   (is_bound ? local_addr.sin_port ==
						       bound_client_port :
					       local_addr.sin_port != 0));

		addrlen = sizeof(peer_addr);
		ASSERT_RES(getpeername(client, (struct sockaddr *)&peer_addr,
				       &addrlen),
			   addrlen == sizeof(peer_addr) &&
				   peer_addr.sin_addr.s_addr ==
					   htonl(INADDR_LOOPBACK) &&
				   peer_addr.sin_port == listener_port);

		int accepted = ASSERT_SUCC(accept(listener, NULL, NULL));
		char request = 'r';
		char response = 's';
		ASSERT_RES(send(client, &request, sizeof(request), 0),
			   _ret == 1);
		ASSERT_RES(recv(accepted, &request, sizeof(request), 0),
			   _ret == 1 && request == 'r');
		ASSERT_RES(send(accepted, &response, sizeof(response), 0),
			   _ret == 1);
		ASSERT_RES(recv(client, &response, sizeof(response), 0),
			   _ret == 1 && response == 's');

		ASSERT_SUCC(close(accepted));
		ASSERT_SUCC(close(client));
	}

	ASSERT_SUCC(close(listener));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sk_unbound));
	ASSERT_SUCC(close(sk_bound));
	ASSERT_SUCC(close(sk_listen));
	ASSERT_SUCC(close(sk_connected));
	ASSERT_SUCC(close(sk_accepted));
}
