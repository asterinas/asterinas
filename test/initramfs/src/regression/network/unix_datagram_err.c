// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <unistd.h>
#include <stddef.h>
#include <sys/poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>

#include "../common/test.h"

static int sk_unbound;
static int sk_bound;
static int sk_connected;

#define UNIX_ADDR(path) \
	((struct sockaddr_un){ .sun_family = AF_UNIX, .sun_path = path })

#define PATH_OFFSET offsetof(struct sockaddr_un, sun_path)

#define UNNAMED_ADDR UNIX_ADDR("")
#define UNNAMED_ADDRLEN PATH_OFFSET

#define BOUND_ADDR UNIX_ADDR("//tmp/B0")
#define BOUND_ADDRLEN (PATH_OFFSET + 9)

FN_BEFORE_ALL(setup)
{
	sk_unbound =
		ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0));

	sk_bound = ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	ASSERT_SUCC(
		bind(sk_bound, (struct sockaddr *)&BOUND_ADDR, BOUND_ADDRLEN));

	sk_connected =
		ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	ASSERT_SUCC(connect(sk_connected, (struct sockaddr *)&BOUND_ADDR,
			    BOUND_ADDRLEN));
}

FN_TEST(getsockname)
{
	struct sockaddr_un addr;
	socklen_t addrlen;

	addrlen = sizeof(addr);
	ASSERT_RES(getsockname(sk_unbound, (struct sockaddr *)&addr, &addrlen),
		   addrlen == UNNAMED_ADDRLEN &&
			   memcmp(&addr, &UNNAMED_ADDR, UNNAMED_ADDRLEN) == 0);

	addrlen = sizeof(addr);
	ASSERT_RES(getsockname(sk_bound, (struct sockaddr *)&addr, &addrlen),
		   addrlen == BOUND_ADDRLEN &&
			   memcmp(&addr, &BOUND_ADDR, BOUND_ADDRLEN) == 0);

	addrlen = sizeof(addr);
	ASSERT_RES(getsockname(sk_connected, (struct sockaddr *)&addr,
			       &addrlen),
		   addrlen == UNNAMED_ADDRLEN &&
			   memcmp(&addr, &UNNAMED_ADDR, UNNAMED_ADDRLEN) == 0);
}

FN_TEST(getpeername)
{
	struct sockaddr_un addr;
	socklen_t addrlen;

	addrlen = sizeof(addr);
	ASSERT_ERRNO(getpeername(sk_unbound, (struct sockaddr *)&addr,
				 &addrlen),
		     ENOTCONN);

	addrlen = sizeof(addr);
	ASSERT_ERRNO(getpeername(sk_bound, (struct sockaddr *)&addr, &addrlen),
		     ENOTCONN);

	addrlen = sizeof(addr);
	ASSERT_RES(getpeername(sk_connected, (struct sockaddr *)&addr,
			       &addrlen),
		   addrlen == BOUND_ADDRLEN &&
			   memcmp(&addr, &BOUND_ADDR, BOUND_ADDRLEN) == 0);
}

FN_TEST(bind)
{
	ASSERT_ERRNO(bind(sk_bound, (struct sockaddr *)&UNIX_ADDR("\0Z"),
			  PATH_OFFSET + 1),
		     EINVAL);

	ASSERT_SUCC(bind(sk_bound, (struct sockaddr *)&UNNAMED_ADDR,
			 UNNAMED_ADDRLEN));
}

FN_TEST(bind_connected)
{
	int fildes[2], sk;
	struct sockaddr_un addr;
	socklen_t addrlen;

	ASSERT_SUCC(socketpair(PF_UNIX, SOCK_DGRAM, 0, fildes));
	sk = ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM, 0));

	ASSERT_SUCC(bind(fildes[0], (struct sockaddr *)&UNIX_ADDR("\0X"),
			 PATH_OFFSET + 2));
	addrlen = sizeof(addr);
	ASSERT_RES(getpeername(fildes[1], (struct sockaddr *)&addr, &addrlen),
		   addrlen == PATH_OFFSET + 2 &&
			   memcmp(&addr, &UNIX_ADDR("\0X"), PATH_OFFSET + 2) ==
				   0);

	ASSERT_SUCC(bind(fildes[1], (struct sockaddr *)&UNIX_ADDR("\0Y"),
			 PATH_OFFSET + 2));
	addrlen = sizeof(addr);
	ASSERT_RES(getpeername(fildes[0], (struct sockaddr *)&addr, &addrlen),
		   addrlen == PATH_OFFSET + 2 &&
			   memcmp(&addr, &UNIX_ADDR("\0Y"), PATH_OFFSET + 2) ==
				   0);

	ASSERT_ERRNO(bind(fildes[0], (struct sockaddr *)&UNIX_ADDR("\0Z"),
			  PATH_OFFSET + 2),
		     EINVAL);
	ASSERT_ERRNO(bind(fildes[1], (struct sockaddr *)&UNIX_ADDR("\0Z"),
			  PATH_OFFSET + 2),
		     EINVAL);
	ASSERT_SUCC(bind(fildes[0], (struct sockaddr *)&UNNAMED_ADDR,
			 UNNAMED_ADDRLEN));
	ASSERT_SUCC(bind(fildes[1], (struct sockaddr *)&UNNAMED_ADDR,
			 UNNAMED_ADDRLEN));

	// Closing the socket will release the bound address.
	// So another socket can bind to it again.
	ASSERT_ERRNO(bind(sk, (struct sockaddr *)&UNIX_ADDR("\0X"),
			  PATH_OFFSET + 2),
		     EADDRINUSE);
	ASSERT_SUCC(close(fildes[0]));
	ASSERT_SUCC(bind(sk, (struct sockaddr *)&UNIX_ADDR("\0X"),
			 PATH_OFFSET + 2));

	// But the released address is still "visible" from
	// the previously connected socket.
	addrlen = sizeof(addr);
	ASSERT_RES(getpeername(fildes[1], (struct sockaddr *)&addr, &addrlen),
		   addrlen == PATH_OFFSET + 2 &&
			   memcmp(&addr, &UNIX_ADDR("\0X"), PATH_OFFSET + 2) ==
				   0);

	ASSERT_SUCC(close(fildes[1]));
	ASSERT_SUCC(close(sk));
}

FN_TEST(connect)
{
	ASSERT_ERRNO(connect(sk_unbound, (struct sockaddr *)&UNIX_ADDR("\0X"),
			     PATH_OFFSET + 2),
		     ECONNREFUSED);

	ASSERT_ERRNO(connect(sk_bound, (struct sockaddr *)&UNIX_ADDR("\0X"),
			     PATH_OFFSET + 2),
		     ECONNREFUSED);

	ASSERT_SUCC(connect(sk_connected, (struct sockaddr *)&BOUND_ADDR,
			    BOUND_ADDRLEN));

	ASSERT_ERRNO(connect(sk_connected, (struct sockaddr *)&UNIX_ADDR("\0X"),
			     PATH_OFFSET + 2),
		     ECONNREFUSED);
}

FN_TEST(listen)
{
	ASSERT_ERRNO(listen(sk_unbound, 10), EOPNOTSUPP);

	ASSERT_ERRNO(listen(sk_bound, 10), EOPNOTSUPP);

	ASSERT_ERRNO(listen(sk_connected, 10), EOPNOTSUPP);
}

FN_TEST(accept)
{
	ASSERT_ERRNO(accept(sk_unbound, NULL, NULL), EOPNOTSUPP);

	ASSERT_ERRNO(accept(sk_bound, NULL, NULL), EOPNOTSUPP);

	ASSERT_ERRNO(accept(sk_connected, NULL, NULL), EOPNOTSUPP);
}

FN_TEST(send)
{
	char buf[1] = { 'z' };

	ASSERT_ERRNO(send(sk_unbound, buf, 1, 0), ENOTCONN);
	ASSERT_ERRNO(send(sk_unbound, buf, 0, 0), ENOTCONN);
	ASSERT_ERRNO(write(sk_unbound, buf, 1), ENOTCONN);
	ASSERT_ERRNO(write(sk_unbound, buf, 0), ENOTCONN);

	ASSERT_ERRNO(send(sk_bound, buf, 1, 0), ENOTCONN);
	ASSERT_ERRNO(send(sk_bound, buf, 0, 0), ENOTCONN);
	ASSERT_ERRNO(write(sk_bound, buf, 1), ENOTCONN);
	ASSERT_ERRNO(write(sk_bound, buf, 0), ENOTCONN);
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
}

FN_TEST(blocking_recv)
{
	int sk1, sk2;
	int status;
	int pid;
	char buf[20];

	// Setup

	sk1 = ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM, 0));
	ASSERT_SUCC(bind(sk1, (struct sockaddr *)&UNIX_ADDR("\0"),
			 PATH_OFFSET + 1));

	sk2 = ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	ASSERT_SUCC(connect(sk2, (struct sockaddr *)&UNIX_ADDR("\0"),
			    PATH_OFFSET + 1));

// Limit the wait in `recv()` in case the child exits without sending
// a message or shutting down the socket.
#define MAKE_TEST(child, retval)                                    \
	pid = ASSERT_SUCC(fork());                                  \
	if (pid == 0) {                                             \
		die_with_worker();                                  \
		usleep(300 * 1000);                                 \
		ASSERT_SUCC(child);                                 \
		exit(0);                                            \
	}                                                           \
                                                                    \
	alarm(5);                                                   \
	ASSERT_RES(recv(sk1, buf, sizeof(buf), 0), _ret == retval); \
	ASSERT_RES(waitpid(pid, &status, 0),                        \
		   _ret == pid && WIFEXITED(status) &&              \
			   WEXITSTATUS(status) == EXIT_SUCCESS);    \
	alarm(0);

	// Test 1: Sends a message resumes the blocked receiving
	MAKE_TEST(send(sk2, "hello", 5, 0), 5);

	// Test 2: Shuts down for reading resumes the blocked receiving
	MAKE_TEST(shutdown(sk1, SHUT_RD), 0);

#undef MAKE_TEST

	// Clean up

	ASSERT_SUCC(close(sk1));
	ASSERT_SUCC(close(sk2));
}

FN_TEST(send_recv_trunc)
{
	char buf[1];

	ASSERT_SUCC(send(sk_connected, "abc", 3, 0));
	ASSERT_SUCC(send(sk_connected, "def", 3, 0));
	ASSERT_SUCC(send(sk_connected, "hij", 3, 0));

	ASSERT_RES(recv(sk_bound, buf, 1, 0), _ret == 1 && buf[0] == 'a');
	ASSERT_RES(recv(sk_bound, buf, 0, 0), _ret == 0);
	ASSERT_RES(recv(sk_bound, buf, 1, 0), _ret == 1 && buf[0] == 'h');
}

FN_TEST(send_recv_zero)
{
	char buf[1];

	buf[0] = 'a';
	ASSERT_SUCC(send(sk_connected, buf, 1, 0));
	buf[0] = 'b';
	ASSERT_SUCC(send(sk_connected, buf, 0, 0));
	buf[0] = 'c';
	ASSERT_SUCC(send(sk_connected, buf, 0, 0));
	buf[0] = 'd';
	ASSERT_SUCC(send(sk_connected, buf, 1, 0));

	ASSERT_RES(recv(sk_bound, buf, 1, 0), _ret == 1 && buf[0] == 'a');
	ASSERT_RES(recv(sk_bound, buf, 1, 0), _ret == 0 && buf[0] == 'a');
	ASSERT_RES(recv(sk_bound, buf, 1, 0), _ret == 0 && buf[0] == 'a');
	ASSERT_RES(recv(sk_bound, buf, 1, 0), _ret == 1 && buf[0] == 'd');
}

FN_TEST(shutdown_connected)
{
	int fildes[2];

	ASSERT_SUCC(socketpair(PF_UNIX, SOCK_DGRAM, 0, fildes));

	ASSERT_SUCC(shutdown(fildes[0], SHUT_RD));
	ASSERT_SUCC(shutdown(fildes[0], SHUT_WR));
	ASSERT_SUCC(shutdown(fildes[0], SHUT_RDWR));

	ASSERT_SUCC(shutdown(fildes[0], SHUT_RD));
	ASSERT_SUCC(shutdown(fildes[0], SHUT_WR));
	ASSERT_SUCC(shutdown(fildes[0], SHUT_RDWR));

	ASSERT_SUCC(close(fildes[0]));
	ASSERT_SUCC(close(fildes[1]));
}

FN_TEST(shutdown_close_send)
{
	int fildes[2];
	struct sockaddr_un addr;
	socklen_t addrlen;

	ASSERT_SUCC(socketpair(PF_UNIX, SOCK_DGRAM, 0, fildes));
	ASSERT_SUCC(bind(fildes[0], (struct sockaddr *)&UNIX_ADDR("\0X"),
			 PATH_OFFSET + 2));

	// Test 1: Sending a message after shutting down the receiver.
	ASSERT_SUCC(shutdown(fildes[0], SHUT_RDWR));
	ASSERT_ERRNO(send(fildes[1], "", 0, 0), EPIPE);

	// The socket is still connected.
	addrlen = sizeof(addr);
	ASSERT_RES(getpeername(fildes[1], (struct sockaddr *)&addr, &addrlen),
		   addrlen == PATH_OFFSET + 2 &&
			   memcmp(&addr, &UNIX_ADDR("\0X"), PATH_OFFSET + 2) ==
				   0);

	// Test 2: Sending a message after closing the receiver.
	ASSERT_SUCC(close(fildes[0]));
	ASSERT_ERRNO(send(fildes[1], "", 0, 0), ECONNREFUSED);

	// The socket is no longer connected.
	ASSERT_ERRNO(send(fildes[1], "", 0, 0), ENOTCONN);
	ASSERT_ERRNO(getpeername(fildes[1], (struct sockaddr *)&addr, &addrlen),
		     ENOTCONN);

	ASSERT_SUCC(close(fildes[1]));
}

FN_TEST(poll)
{
	int sk;
	struct pollfd pfd = { .events = POLLIN | POLLOUT | POLLRDHUP };

	sk = ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM, 0));
	pfd.fd = sk;

	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLOUT);

	ASSERT_SUCC(shutdown(sk, SHUT_WR));
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLOUT);

	ASSERT_SUCC(shutdown(sk, SHUT_RD));
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP | POLLHUP));

	ASSERT_SUCC(
		bind(sk, (struct sockaddr *)&UNIX_ADDR("\0"), PATH_OFFSET + 1));
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP | POLLHUP));

	ASSERT_SUCC(connect(sk, (struct sockaddr *)&BOUND_ADDR, BOUND_ADDRLEN));
	ASSERT_RES(poll(&pfd, 1, 0),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDHUP | POLLHUP));

	ASSERT_SUCC(close(sk));
}

FN_TEST(poll_connected_close)
{
	int fildes[2];
	struct pollfd pfd = { .events = POLLIN | POLLOUT | POLLRDHUP };

	ASSERT_SUCC(socketpair(PF_UNIX, SOCK_DGRAM, 0, fildes));

	pfd.fd = fildes[1];
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLOUT);

	ASSERT_SUCC(close(fildes[0]));

	pfd.fd = fildes[1];
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLOUT);

	ASSERT_SUCC(close(fildes[1]));
}

FN_TEST(poll_connected_shutdown)
{
	int fildes[2];
	struct pollfd pfd = { .events = POLLIN | POLLOUT | POLLRDHUP };

#define MAKE_TEST(shut, ev1)                                     \
	ASSERT_SUCC(socketpair(PF_UNIX, SOCK_DGRAM, 0, fildes)); \
                                                                 \
	ASSERT_SUCC(shutdown(fildes[0], shut));                  \
                                                                 \
	pfd.fd = fildes[0];                                      \
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == (ev1));      \
                                                                 \
	pfd.fd = fildes[1];                                      \
	ASSERT_RES(poll(&pfd, 1, 0), pfd.revents == POLLOUT);    \
                                                                 \
	ASSERT_SUCC(close(fildes[0]));                           \
	ASSERT_SUCC(close(fildes[1]));

	MAKE_TEST(SHUT_RD, POLLIN | POLLOUT | POLLRDHUP);

	MAKE_TEST(SHUT_WR, POLLOUT);

	MAKE_TEST(SHUT_RDWR, POLLIN | POLLOUT | POLLRDHUP | POLLHUP);

#undef MAKE_TEST
}

// See also `zero_reads_always_succeed` in `pipe_err.c`
FN_TEST(zero_recvs_may_fail)
{
	int fildes[2];
	char buf[1] = { 'z' };

	ASSERT_SUCC(socketpair(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0, fildes));

	ASSERT_ERRNO(recv(fildes[0], buf, 0, 0), EAGAIN);

	ASSERT_RES(send(fildes[1], buf, 1, 0), _ret == 1);
	ASSERT_SUCC(recv(fildes[0], buf, 0, 0));

	ASSERT_SUCC(close(fildes[0]));
	ASSERT_SUCC(close(fildes[1]));
}

// See also `zero_writes_always_succeed` in `pipe_err.c`
FN_TEST(zero_sends_may_fail)
{
	int fildes[2];
	char buf[1] = { 'z' };

	ASSERT_SUCC(socketpair(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0, fildes));

	ASSERT_SUCC(send(fildes[1], buf, 0, 0));

	ASSERT_SUCC(close(fildes[0]));
	ASSERT_ERRNO(send(fildes[1], buf, 0, 0), ECONNREFUSED);

	ASSERT_SUCC(close(fildes[1]));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sk_unbound));

	ASSERT_SUCC(close(sk_bound));

	ASSERT_SUCC(close(sk_connected));

	ASSERT_SUCC(unlink(BOUND_ADDR.sun_path));
}
