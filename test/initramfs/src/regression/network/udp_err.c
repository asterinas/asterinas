// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <unistd.h>
#include <sys/signal.h>
#include <sys/socket.h>
#include <sys/poll.h>
#include <sys/mman.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <fcntl.h>

#include "../common/test.h"

static struct sockaddr_in sk_addr;

#define C_PORT htons(0x1234)

static int sk_unbound;
static int sk_bound;
static int sk_connected;

FN_BEFORE_ALL(setup)
{
	signal(SIGPIPE, SIG_IGN);

	sk_addr.sin_family = AF_INET;
	sk_addr.sin_port = htons(8080);
	ASSERT(inet_aton("127.0.0.1", &sk_addr.sin_addr) != 0);

	sk_unbound =
		ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0));

	sk_bound = ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	sk_addr.sin_port = C_PORT;
	ASSERT_SUCC(
		bind(sk_bound, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	sk_connected =
		ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	sk_addr.sin_port = C_PORT;
	ASSERT_SUCC(connect(sk_connected, (struct sockaddr *)&sk_addr,
			    sizeof(sk_addr)));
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

	ASSERT_RES(getsockname(sk_connected, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port != C_PORT);
}

FN_TEST(getpeername)
{
	struct sockaddr_in saddr = { .sin_port = 0xbeef };
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);

	ASSERT_ERRNO(getpeername(sk_unbound, psaddr, &addrlen), ENOTCONN);

	ASSERT_ERRNO(getpeername(sk_bound, psaddr, &addrlen), ENOTCONN);

	ASSERT_RES(getpeername(sk_connected, psaddr, &addrlen),
		   addrlen == sizeof(saddr) && saddr.sin_port == C_PORT);
}

FN_TEST(send)
{
	char buf[1] = { 'z' };

	ASSERT_ERRNO(send(sk_unbound, buf, 1, 0), EDESTADDRREQ);
	ASSERT_ERRNO(send(sk_unbound, buf, 0, 0), EDESTADDRREQ);
	ASSERT_ERRNO(write(sk_unbound, buf, 1), EDESTADDRREQ);
	ASSERT_ERRNO(write(sk_unbound, buf, 0), EDESTADDRREQ);

	ASSERT_ERRNO(send(sk_bound, buf, 1, 0), EDESTADDRREQ);
	ASSERT_ERRNO(send(sk_bound, buf, 0, 0), EDESTADDRREQ);
	ASSERT_ERRNO(write(sk_bound, buf, 1), EDESTADDRREQ);
	ASSERT_ERRNO(write(sk_bound, buf, 0), EDESTADDRREQ);
}

FN_TEST(recv)
{
	char buf[1] = { 'z' };

	ASSERT_ERRNO(recv(sk_unbound, buf, 1, 0), EAGAIN);
	ASSERT_ERRNO(recv(sk_unbound, buf, 0, 0), EAGAIN);
	ASSERT_ERRNO(read(sk_unbound, buf, 1), EAGAIN);
	ASSERT_SUCC(read(sk_unbound, buf, 0));

	ASSERT_ERRNO(recv(sk_bound, buf, 1, 0), EAGAIN);
	ASSERT_ERRNO(recv(sk_bound, buf, 0, 0), EAGAIN);
	ASSERT_ERRNO(read(sk_bound, buf, 1), EAGAIN);
	ASSERT_SUCC(read(sk_bound, buf, 0));

	ASSERT_ERRNO(recv(sk_connected, buf, 1, 0), EAGAIN);
	ASSERT_ERRNO(recv(sk_connected, buf, 0, 0), EAGAIN);
	ASSERT_ERRNO(read(sk_connected, buf, 1), EAGAIN);
	ASSERT_SUCC(read(sk_connected, buf, 0));
}

FN_TEST(send_and_recv)
{
	char buf[1];
	struct sockaddr_in saddr;
	socklen_t addrlen = sizeof(saddr);

	sk_addr.sin_port = C_PORT;
	buf[0] = 'a';
	ASSERT_RES(sendto(sk_bound, buf, 1, 0, (struct sockaddr *)&sk_addr,
			  sizeof(sk_addr)),
		   _ret == 1);

	buf[0] = 'b';
	ASSERT_RES(send(sk_connected, buf, 1, 0), _ret == 1);

	saddr.sin_port = 0;
	buf[0] = 0;
	ASSERT_RES(recvfrom(sk_bound, buf, 1, 0, (struct sockaddr *)&saddr,
			    &addrlen),
		   _ret == 1 && addrlen == sizeof(sk_addr) &&
			   saddr.sin_port == C_PORT && buf[0] == 'a');

	saddr.sin_port = 0;
	buf[0] = 0;
	ASSERT_RES(recvfrom(sk_bound, buf, 1, 0, (struct sockaddr *)&saddr,
			    &addrlen),
		   _ret == 1 && addrlen == sizeof(sk_addr) &&
			   saddr.sin_port != C_PORT && buf[0] == 'b');
}

FN_TEST(bind)
{
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	ASSERT_ERRNO(bind(sk_unbound, psaddr, addrlen - 1), EINVAL);

	ASSERT_ERRNO(bind(sk_bound, psaddr, addrlen), EINVAL);

	ASSERT_ERRNO(bind(sk_connected, psaddr, addrlen), EINVAL);
}

FN_TEST(bind_reuseaddr)
{
	sk_addr.sin_port = htons(8081);
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	int disable = 0;
	int enable = 1;
	int sk1 = ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	int sk2 = ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0));

	ASSERT_SUCC(bind(sk1, psaddr, addrlen));

	ASSERT_ERRNO(bind(sk2, psaddr, addrlen), EADDRINUSE);

	ASSERT_SUCC(setsockopt(sk1, SOL_SOCKET, SO_REUSEADDR, &disable,
			       sizeof(disable)));
	ASSERT_SUCC(setsockopt(sk2, SOL_SOCKET, SO_REUSEADDR, &enable,
			       sizeof(enable)));
	ASSERT_ERRNO(bind(sk2, psaddr, addrlen), EADDRINUSE);

	ASSERT_SUCC(setsockopt(sk1, SOL_SOCKET, SO_REUSEADDR, &enable,
			       sizeof(enable)));
	ASSERT_SUCC(setsockopt(sk2, SOL_SOCKET, SO_REUSEADDR, &disable,
			       sizeof(disable)));
	ASSERT_ERRNO(bind(sk2, psaddr, addrlen), EADDRINUSE);

	ASSERT_SUCC(setsockopt(sk1, SOL_SOCKET, SO_REUSEADDR, &disable,
			       sizeof(disable)));
	ASSERT_SUCC(setsockopt(sk2, SOL_SOCKET, SO_REUSEADDR, &enable,
			       sizeof(enable)));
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
	ASSERT_ERRNO(listen(sk_unbound, 2), EOPNOTSUPP);

	ASSERT_ERRNO(listen(sk_bound, 2), EOPNOTSUPP);

	ASSERT_ERRNO(listen(sk_connected, 2), EOPNOTSUPP);
}

FN_TEST(accept)
{
	struct sockaddr_in saddr;
	struct sockaddr *psaddr = (struct sockaddr *)&saddr;
	socklen_t addrlen = sizeof(saddr);

	ASSERT_ERRNO(accept(sk_unbound, psaddr, &addrlen), EOPNOTSUPP);

	ASSERT_ERRNO(accept(sk_bound, psaddr, &addrlen), EOPNOTSUPP);

	ASSERT_ERRNO(accept(sk_connected, psaddr, &addrlen), EOPNOTSUPP);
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

	pfd.fd = sk_connected;
	ASSERT_RES(poll(&pfd, 1, 0),
		   (pfd.revents & (POLLIN | POLLOUT)) == POLLOUT);
}

FN_TEST(connect)
{
	struct sockaddr *psaddr = (struct sockaddr *)&sk_addr;
	socklen_t addrlen = sizeof(sk_addr);

	ASSERT_SUCC(connect(sk_connected, psaddr, addrlen));
}

FN_TEST(sendmsg_and_recvmsg)
{
	struct sockaddr_in saddr;
	socklen_t addrlen = sizeof(saddr);

	sk_addr.sin_port = C_PORT;

	struct msghdr msg = { 0 };
	struct iovec iov[1];
	char *message = "Message";
	iov[0].iov_base = message;
	iov[0].iov_len = strlen(message);
	msg.msg_iov = iov;
	msg.msg_iovlen = 1;
	msg.msg_name = (struct sockaddr *)&sk_addr;
	msg.msg_namelen = addrlen;

	// TEST CASE 1: Send one message and receive one message

	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(message));

#define BUFFER_SIZE 50
	char buffer[BUFFER_SIZE];
	iov[0].iov_base = buffer;
	iov[0].iov_len = BUFFER_SIZE;
	msg.msg_name = 0;
	ASSERT_RES(recvmsg(sk_bound, &msg, 0),
		   _ret == strlen(message) && strcmp(message, buffer) == 0);

	// TEST CASE 2: Send two messages and receive two messages

	iov[0].iov_base = message;
	iov[0].iov_len = strlen(message);
	msg.msg_name = (struct sockaddr *)&sk_addr;
	msg.msg_namelen = addrlen;

	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(message));
	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(message));

	iov[0].iov_base = buffer;
	iov[0].iov_len = BUFFER_SIZE;

	ASSERT_RES(recvmsg(sk_bound, &msg, 0),
		   _ret == strlen(message) && strcmp(message, buffer) == 0);
	ASSERT_RES(recvmsg(sk_bound, &msg, 0),
		   _ret == strlen(message) && strcmp(message, buffer) == 0);
}

FN_TEST(sendmsg_and_recvmsg_bad_buffer)
{
	struct sockaddr_in saddr;
	socklen_t addrlen = sizeof(saddr);

	sk_addr.sin_port = C_PORT;

	struct msghdr msg = { 0 };
	struct iovec iov[2];
	msg.msg_name = (struct sockaddr *)&sk_addr;
	msg.msg_namelen = addrlen;

	// TEST CASE 1: Send via a partially bad send buffer

	char *good_buffer = "abc";
	char *bad_buffer = (char *)1;
	iov[0].iov_base = good_buffer;
	iov[0].iov_len = strlen(good_buffer);
	iov[1].iov_base = bad_buffer;
	iov[1].iov_len = 1;
	msg.msg_iov = iov;
	msg.msg_iovlen = 2;
	ASSERT_ERRNO(sendmsg(sk_connected, &msg, 0), EFAULT);

	// TEST CASE 2: Receive via a fully or partially bad receive buffer

	iov[0].iov_base = good_buffer;
	iov[0].iov_len = strlen(good_buffer);
	msg.msg_iov = iov;
	msg.msg_iovlen = 1;

	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(good_buffer));
	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(good_buffer));
	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(good_buffer));
	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(good_buffer));
	ASSERT_RES(sendmsg(sk_connected, &msg, 0), _ret == strlen(good_buffer));

	sleep(1);

	char recv_buffer[4096] = { 0 };
	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = 1;
	ASSERT_RES(recvmsg(sk_bound, &msg, 0), _ret == 1);

	iov[0].iov_base = (char *)1;
	iov[0].iov_len = 4096;
	ASSERT_ERRNO(recvmsg(sk_bound, &msg, 0), EFAULT);

	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = 1;
	iov[1].iov_base = (char *)1;
	iov[1].iov_len = 1;
	msg.msg_iovlen = 2;
	ASSERT_ERRNO(recvmsg(sk_bound, &msg, 0), EFAULT);

	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = 4096;
	msg.msg_iovlen = 1;
	ASSERT_RES(recvmsg(sk_bound, &msg, 0), _ret == strlen(good_buffer));

	iov[0].iov_base = recv_buffer;
	iov[0].iov_len = 4096;
	iov[1].iov_base = (char *)1;
	iov[1].iov_len = 1;
	msg.msg_iovlen = 2;
	ASSERT_RES(recvmsg(sk_bound, &msg, 0), _ret == strlen(good_buffer));

	// A partially or fully bad buffer still dequeues the received packet.
	// Therefore, no more packets can be received.
	ASSERT_ERRNO(recvmsg(sk_bound, &msg, 0), EAGAIN);
}

FN_TEST(sendmsg_and_recvmsg_large_buffer)
{
	const size_t buffer_size = 65536;
	const size_t valid_sizes[] = { 1400, 65535 /* Ethernet */ -
						     20 /* IP */ -
						     8 /* UDP */ };
	const size_t too_long_size = 65535 - 20 - 8 + 1;

	char *send_buffer, *recv_buffer;

	send_buffer = malloc(buffer_size);
	recv_buffer = malloc(buffer_size);

	memset(send_buffer, 'i', buffer_size);
	memset(recv_buffer, 'j', buffer_size);

	sk_addr.sin_port = C_PORT;

	for (size_t i = 0; i < sizeof(valid_sizes) / sizeof(valid_sizes[0]);
	     ++i) {
		size_t size = valid_sizes[i];

		memset(send_buffer, 'x', size);
		ASSERT_RES(sendto(sk_connected, send_buffer, size, 0,
				  (struct sockaddr *)&sk_addr, sizeof(sk_addr)),
			   _ret == size);
	}

	sleep(1);

	for (size_t i = 0; i < sizeof(valid_sizes) / sizeof(valid_sizes[0]);
	     ++i) {
		size_t size = valid_sizes[i];

		memset(recv_buffer, 'y', size);
		ASSERT_RES(recv(sk_bound, recv_buffer, size, 0),
			   _ret == size &&
				   memcmp(send_buffer, recv_buffer, size) == 0);
	}

	ASSERT_ERRNO(sendto(sk_connected, send_buffer, too_long_size, 0,
			    (struct sockaddr *)&sk_addr, sizeof(sk_addr)),
		     EMSGSIZE);

	free(send_buffer);
	free(recv_buffer);
}

FN_TEST(sendmsg_and_recvmsg_disk_buffer)
{
	static char buf[4096] __attribute__((aligned(4096)));

	int fd;
	char *mapped;

	fd = ASSERT_SUCC(open("/ext2/payload",
			      O_DIRECT | O_RDWR | O_TRUNC | O_CREAT, 0644));
	mapped = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	ASSERT(mapped != MAP_FAILED);

	buf[0] = 'x';
	buf[1] = 'y';
	ASSERT_RES(write(fd, buf, sizeof(buf)), _ret == sizeof(buf));

	ASSERT_RES(sendto(sk_connected, mapped, 1, 0,
			  (struct sockaddr *)&sk_addr, sizeof(sk_addr)),
		   _ret == 1);
	sleep(1);
	ASSERT_RES(recv(sk_bound, mapped + 1, 1, 0), _ret == 1);

	ASSERT_SUCC(lseek(fd, 0, SEEK_SET));
	ASSERT_RES(read(fd, buf, sizeof(buf)),
		   _ret == sizeof(buf) && buf[0] == 'x' && buf[1] == 'x');

	ASSERT_SUCC(munmap(mapped, 4096));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink("/ext2/payload"));
}

FN_TEST(self_connect)
{
	int sk;
	char buf[5];

	sk = ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM, 0));

	sk_addr.sin_port = htons(7777);
	ASSERT_SUCC(bind(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));
	ASSERT_SUCC(connect(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	ASSERT_RES(write(sk, "hello", 5), _ret == 5);
	ASSERT_RES(read(sk, buf, 5), _ret == 5 && memcmp(buf, "hello", 5) == 0);

	ASSERT_SUCC(close(sk));
}

FN_TEST(bind_tcp_and_udp_to_same_port)
{
	int tcp = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));
	int udp = ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM, 0));

	sk_addr.sin_port = htons(8082);

	ASSERT_SUCC(bind(tcp, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));
	ASSERT_SUCC(listen(tcp, 1));
	ASSERT_SUCC(bind(udp, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	ASSERT_SUCC(close(tcp));
	ASSERT_SUCC(close(udp));
}

FN_TEST(connect_loopback_network)
{
	const char message[] = "hello";
	char buffer[sizeof(message)] = { 0 };
	int receiver = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	int sender = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	struct sockaddr_in remote = {
		.sin_family = AF_INET,
		.sin_port = 0,
	};
	struct sockaddr_in local = { 0 };
	socklen_t remote_len = sizeof(remote);
	socklen_t local_len = sizeof(local);

	ASSERT_RES(inet_pton(AF_INET, "127.0.0.53", &remote.sin_addr),
		   _ret == 1);
	ASSERT_SUCC(bind(receiver, (struct sockaddr *)&remote, sizeof(remote)));
	ASSERT_RES(getsockname(receiver, (struct sockaddr *)&remote,
			       &remote_len),
		   remote_len == sizeof(remote) &&
			   remote.sin_addr.s_addr == inet_addr("127.0.0.53"));
	ASSERT_SUCC(
		connect(sender, (struct sockaddr *)&remote, sizeof(remote)));
	ASSERT_RES(getsockname(sender, (struct sockaddr *)&local, &local_len),
		   local_len == sizeof(local) &&
			   local.sin_addr.s_addr == htonl(INADDR_LOOPBACK));
	ASSERT_RES(send(sender, message, sizeof(message), 0),
		   _ret == sizeof(message));
	ASSERT_RES(recv(receiver, buffer, sizeof(buffer), 0),
		   _ret == sizeof(message) &&
			   memcmp(buffer, message, sizeof(message)) == 0);

	ASSERT_SUCC(close(receiver));
	ASSERT_SUCC(close(sender));
}

FN_TEST(connect_ipv4_unspecified)
{
	int sk = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	struct sockaddr_in remote = {
		.sin_family = AF_INET,
		.sin_port = htons(8080),
		.sin_addr.s_addr = htonl(INADDR_ANY),
	};
	struct sockaddr_in local = { 0 };
	struct sockaddr_in peer = { 0 };
	socklen_t local_len = sizeof(local);
	socklen_t peer_len = sizeof(peer);

	ASSERT_SUCC(connect(sk, (struct sockaddr *)&remote, sizeof(remote)));
	ASSERT_RES(getsockname(sk, (struct sockaddr *)&local, &local_len),
		   local_len == sizeof(local) &&
			   local.sin_addr.s_addr == htonl(INADDR_LOOPBACK));
	ASSERT_RES(getpeername(sk, (struct sockaddr *)&peer, &peer_len),
		   peer_len == sizeof(peer) &&
			   peer.sin_addr.s_addr == htonl(INADDR_LOOPBACK));

	ASSERT_SUCC(close(sk));
}

// FIXME: Asterinas does not support IPv6 for UDP sockets yet.
#ifndef __asterinas__
FN_TEST(connect_ipv6_unspecified)
{
	int sk = ASSERT_SUCC(socket(AF_INET6, SOCK_DGRAM, 0));
	struct sockaddr_in6 remote6 = {
		.sin6_family = AF_INET6,
		.sin6_port = htons(8080),
		.sin6_addr = IN6ADDR_ANY_INIT,
	};
	struct sockaddr_in6 local6 = { 0 };
	struct sockaddr_in6 peer6 = { 0 };
	struct in6_addr loopback = IN6ADDR_LOOPBACK_INIT;
	socklen_t local6_len = sizeof(local6);
	socklen_t peer6_len = sizeof(peer6);

	ASSERT_SUCC(connect(sk, (struct sockaddr *)&remote6, sizeof(remote6)));
	ASSERT_RES(getsockname(sk, (struct sockaddr *)&local6, &local6_len),
		   local6_len == sizeof(local6) &&
			   memcmp(&local6.sin6_addr, &loopback,
				  sizeof(loopback)) == 0);
	ASSERT_RES(getpeername(sk, (struct sockaddr *)&peer6, &peer6_len),
		   peer6_len == sizeof(peer6) &&
			   memcmp(&peer6.sin6_addr, &loopback,
				  sizeof(loopback)) == 0);

	ASSERT_SUCC(close(sk));
}
#endif

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sk_unbound));
	ASSERT_SUCC(close(sk_bound));
	ASSERT_SUCC(close(sk_connected));
}
