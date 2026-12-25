// SPDX-License-Identifier: MPL-2.0

/*
 * UNIX stream socket-related socket options.
 */

#include <stdlib.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <unistd.h>
#include <arpa/inet.h>
#include <sys/un.h>
#include <stdbool.h>
#include <sys/wait.h>
#include "../common/test.h"

static int sk_unbound;
static int sk_listen;
static int sk_connected;
static int sk_accepted;
static int sk_tcp;
static struct sockaddr_un addr = { .sun_family = AF_UNIX,
				   .sun_path = "/tmp/sock_option_test" };

FN_BEFORE_ALL(create_sockets)
{
	sk_unbound = ASSERT_SUCC(socket(PF_UNIX, SOCK_STREAM, 0));

	sk_listen = ASSERT_SUCC(socket(PF_UNIX, SOCK_STREAM, 0));
	ASSERT_SUCC(bind(sk_listen, (struct sockaddr *)&addr, sizeof(addr)));
	ASSERT_SUCC(listen(sk_listen, 3));

	sk_connected = ASSERT_SUCC(socket(PF_UNIX, SOCK_STREAM, 0));
	ASSERT_SUCC(
		connect(sk_connected, (struct sockaddr *)&addr, sizeof(addr)));

	sk_accepted = ASSERT_SUCC(accept(sk_listen, NULL, NULL));

	sk_tcp = ASSERT_SUCC(socket(AF_INET, SOCK_STREAM, 0));
}

FN_TEST(priority)
{
	int val = 0;
	socklen_t len = sizeof(val);

	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_PRIORITY, &val, &len),
		   val == 0);

	val = -1;
	ASSERT_SUCC(setsockopt(sk_listen, SOL_SOCKET, SO_PRIORITY, &val, len));
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_PRIORITY, &val, &len),
		   val == -1);

	val = 100;
	ASSERT_SUCC(
		setsockopt(sk_connected, SOL_SOCKET, SO_PRIORITY, &val, len));
	ASSERT_RES(getsockopt(sk_connected, SOL_SOCKET, SO_PRIORITY, &val,
			      &len),
		   val == 100);
}

FN_TEST(socket_timeout)
{
	struct sockaddr_un timeout_addr = {
		.sun_family = AF_UNIX, .sun_path = "/tmp/sock_timeout_test"
	};
	struct timeval timeout;
	socklen_t timeout_len;
	char buf;

	timeout = (struct timeval){ .tv_sec = 0, .tv_usec = 100000 };
	ASSERT_SUCC(setsockopt(sk_listen, SOL_SOCKET, SO_RCVTIMEO, &timeout,
			       sizeof(timeout)));
	timeout = (struct timeval){ .tv_sec = 0, .tv_usec = 200000 };
	ASSERT_SUCC(setsockopt(sk_listen, SOL_SOCKET, SO_SNDTIMEO, &timeout,
			       sizeof(timeout)));

	timeout_len = sizeof(timeout);
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_RCVTIMEO, &timeout,
			      &timeout_len),
		   timeout.tv_sec == 0 && timeout.tv_usec == 100000 &&
			   timeout_len == sizeof(timeout));

	timeout_len = sizeof(timeout);
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_SNDTIMEO, &timeout,
			      &timeout_len),
		   timeout.tv_sec == 0 && timeout.tv_usec == 200000 &&
			   timeout_len == sizeof(timeout));

	int sk_timeout_listen = ASSERT_SUCC(socket(PF_UNIX, SOCK_STREAM, 0));
	ASSERT_SUCC(bind(sk_timeout_listen, (struct sockaddr *)&timeout_addr,
			 sizeof(timeout_addr)));
	ASSERT_SUCC(listen(sk_timeout_listen, 0));

	int sk_queued = ASSERT_SUCC(socket(PF_UNIX, SOCK_STREAM, 0));
	ASSERT_SUCC(connect(sk_queued, (struct sockaddr *)&timeout_addr,
			    sizeof(timeout_addr)));
	int sk_blocked = ASSERT_SUCC(socket(PF_UNIX, SOCK_STREAM, 0));
	ASSERT_SUCC(setsockopt(sk_blocked, SOL_SOCKET, SO_SNDTIMEO, &timeout,
			       sizeof(timeout)));
	ASSERT_ERRNO(connect(sk_blocked, (struct sockaddr *)&timeout_addr,
			     sizeof(timeout_addr)),
		     EAGAIN);
	ASSERT_SUCC(close(sk_blocked));
	ASSERT_SUCC(close(sk_queued));
	ASSERT_SUCC(close(sk_timeout_listen));
	ASSERT_SUCC(unlink(timeout_addr.sun_path));

	timeout = (struct timeval){ .tv_sec = 0, .tv_usec = 100000 };
	ASSERT_SUCC(setsockopt(sk_connected, SOL_SOCKET, SO_RCVTIMEO, &timeout,
			       sizeof(timeout)));
	ASSERT_ERRNO(recv(sk_connected, &buf, sizeof(buf), 0), EAGAIN);

	int sk_client = ASSERT_SUCC(socket(PF_UNIX, SOCK_STREAM, 0));
	ASSERT_SUCC(connect(sk_client, (struct sockaddr *)&addr, sizeof(addr)));
	int sk_server = ASSERT_SUCC(accept(sk_listen, NULL, NULL));

	timeout_len = sizeof(timeout);
	ASSERT_RES(getsockopt(sk_server, SOL_SOCKET, SO_RCVTIMEO, &timeout,
			      &timeout_len),
		   timeout.tv_sec == 0 && timeout.tv_usec == 0 &&
			   timeout_len == sizeof(timeout));

	timeout_len = sizeof(timeout);
	ASSERT_RES(getsockopt(sk_server, SOL_SOCKET, SO_SNDTIMEO, &timeout,
			      &timeout_len),
		   timeout.tv_sec == 0 && timeout.tv_usec == 0 &&
			   timeout_len == sizeof(timeout));

	ASSERT_SUCC(close(sk_client));
	ASSERT_SUCC(close(sk_server));

	timeout = (struct timeval){ .tv_sec = 0, .tv_usec = 0 };
	ASSERT_SUCC(setsockopt(sk_listen, SOL_SOCKET, SO_RCVTIMEO, &timeout,
			       sizeof(timeout)));
	ASSERT_SUCC(setsockopt(sk_listen, SOL_SOCKET, SO_SNDTIMEO, &timeout,
			       sizeof(timeout)));
	ASSERT_SUCC(setsockopt(sk_connected, SOL_SOCKET, SO_RCVTIMEO, &timeout,
			       sizeof(timeout)));
}

FN_TEST(acceptconn)
{
	int val = 0;
	socklen_t len = sizeof(val);

	ASSERT_ERRNO(setsockopt(sk_unbound, SOL_SOCKET, SO_ACCEPTCONN, &val,
				len),
		     ENOPROTOOPT);

	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_ACCEPTCONN, &val,
			      &len),
		   val == 0 && len == 4);
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_ACCEPTCONN, &val, &len),
		   val == 1 && len == 4);
	ASSERT_RES(getsockopt(sk_accepted, SOL_SOCKET, SO_ACCEPTCONN, &val,
			      &len),
		   val == 0 && len == 4);
	ASSERT_RES(getsockopt(sk_connected, SOL_SOCKET, SO_ACCEPTCONN, &val,
			      &len),
		   val == 0 && len == 4);
	ASSERT_RES(getsockopt(sk_tcp, SOL_SOCKET, SO_ACCEPTCONN, &val, &len),
		   val == 0 && len == 4);
}

FN_TEST(socket_type)
{
	int type = -1;
	socklen_t type_len = sizeof(type);

	ASSERT_ERRNO(setsockopt(sk_unbound, SOL_SOCKET, SO_TYPE, &type,
				type_len),
		     ENOPROTOOPT);

	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_TYPE, &type,
			      &type_len),
		   type == SOCK_STREAM && type_len == sizeof(type));

	int sk_dgram =
		ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	ASSERT_RES(getsockopt(sk_dgram, SOL_SOCKET, SO_TYPE, &type, &type_len),
		   type == SOCK_DGRAM && type_len == sizeof(type));
	ASSERT_SUCC(close(sk_dgram));

	int seqpacket_fds[2];
	ASSERT_SUCC(socketpair(PF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK, 0,
			       seqpacket_fds));
	ASSERT_RES(getsockopt(seqpacket_fds[0], SOL_SOCKET, SO_TYPE, &type,
			      &type_len),
		   type == SOCK_SEQPACKET && type_len == sizeof(type));
	ASSERT_SUCC(close(seqpacket_fds[0]));
	ASSERT_SUCC(close(seqpacket_fds[1]));
}

FN_TEST(socket_protocol)
{
	int protocol = -1;
	socklen_t protocol_len = sizeof(protocol);

	ASSERT_ERRNO(setsockopt(sk_unbound, SOL_SOCKET, SO_PROTOCOL, &protocol,
				protocol_len),
		     ENOPROTOOPT);

	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_PROTOCOL, &protocol,
			      &protocol_len),
		   protocol == 0 && protocol_len == sizeof(protocol));

	int sk_dgram =
		ASSERT_SUCC(socket(PF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0));
	protocol = -1;
	ASSERT_RES(getsockopt(sk_dgram, SOL_SOCKET, SO_PROTOCOL, &protocol,
			      &protocol_len),
		   protocol == 0 && protocol_len == sizeof(protocol));
	ASSERT_SUCC(close(sk_dgram));
}

FN_TEST(pass_cred)
{
	int val = 0;
	socklen_t len = sizeof(val);

	ASSERT_RES(getsockopt(sk_tcp, SOL_SOCKET, SO_PASSCRED, &val, &len),
		   len == 4 && val == 0);
	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_PASSCRED, &val, &len),
		   len == 4 && val == 0);
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_PASSCRED, &val, &len),
		   len == 4 && val == 0);
	ASSERT_RES(getsockopt(sk_connected, SOL_SOCKET, SO_PASSCRED, &val,
			      &len),
		   len == 4 && val == 0);

	val = 100;
	ASSERT_SUCC(setsockopt(sk_tcp, SOL_SOCKET, SO_PASSCRED, &val, len));
	ASSERT_SUCC(setsockopt(sk_unbound, SOL_SOCKET, SO_PASSCRED, &val, len));
	ASSERT_SUCC(setsockopt(sk_listen, SOL_SOCKET, SO_PASSCRED, &val, len));
	ASSERT_SUCC(
		setsockopt(sk_connected, SOL_SOCKET, SO_PASSCRED, &val, len));

	ASSERT_RES(getsockopt(sk_tcp, SOL_SOCKET, SO_PASSCRED, &val, &len),
		   len == 4 && val == 1);
	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_PASSCRED, &val, &len),
		   len == 4 && val == 1);
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_PASSCRED, &val, &len),
		   len == 4 && val == 1);
	ASSERT_RES(getsockopt(sk_connected, SOL_SOCKET, SO_PASSCRED, &val,
			      &len),
		   len == 4 && val == 1);
}

FN_TEST(peer_cred)
{
	struct cred {
		pid_t pid;
		uid_t uid;
		gid_t gid;
	};

	struct cred ucred = {};
	socklen_t len = sizeof(ucred);

	ASSERT_ERRNO(setsockopt(sk_tcp, SOL_SOCKET, SO_PEERCRED, &ucred, len),
		     ENOPROTOOPT);
	ASSERT_RES(getsockopt(sk_tcp, SOL_SOCKET, SO_PEERCRED, &ucred, &len),
		   ucred.pid == 0 && ucred.uid == -1 && ucred.gid == -1);

	ASSERT_ERRNO(setsockopt(sk_unbound, SOL_SOCKET, SO_PEERCRED, &ucred,
				len),
		     ENOPROTOOPT);
	ASSERT_RES(getsockopt(sk_unbound, SOL_SOCKET, SO_PEERCRED, &ucred,
			      &len),
		   ucred.pid == 0 && ucred.uid == -1 && ucred.gid == -1);

	pid_t pid = getpid();
	uid_t uid = geteuid();
	gid_t gid = getegid();

	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_PEERCRED, &ucred, &len),
		   ucred.pid == pid && ucred.uid == uid && ucred.gid == gid);
	ASSERT_RES(getsockopt(sk_accepted, SOL_SOCKET, SO_PEERCRED, &ucred,
			      &len),
		   ucred.pid == pid && ucred.uid == uid && ucred.gid == gid);
	ASSERT_RES(getsockopt(sk_connected, SOL_SOCKET, SO_PEERCRED, &ucred,
			      &len),
		   ucred.pid == pid && ucred.uid == uid && ucred.gid == gid);

	// Test listen socket
	int child_pid = ASSERT_SUCC(fork());
	if (child_pid == 0) {
		// Child process
		int sk_connect_new =
			ASSERT_SUCC(socket(AF_UNIX, SOCK_STREAM, 0));
		ASSERT_SUCC(connect(sk_connect_new, (struct sockaddr *)&addr,
				    sizeof(addr)));
		ASSERT_RES(getsockopt(sk_connect_new, SOL_SOCKET, SO_PEERCRED,
				      &ucred, &len),
			   ucred.pid == pid && ucred.uid == uid &&
				   ucred.gid == gid);
		ASSERT_SUCC(close(sk_connect_new));
		exit(0);
	}

	// The connection stays queued after the child exits.
	// Check for a failed `connect()` before blocking in `accept()`.
	int status = 0;
	ASSERT_RES(wait4(child_pid, &status, 0, NULL),
		   _ret == child_pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);

	int sk_accepted_new = ASSERT_SUCC(accept(sk_listen, NULL, NULL));
	ASSERT_RES(getsockopt(sk_accepted_new, SOL_SOCKET, SO_PEERCRED, &ucred,
			      &len),
		   ucred.pid == child_pid && ucred.uid == uid &&
			   ucred.gid == gid);
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_PEERCRED, &ucred, &len),
		   ucred.pid == pid && ucred.uid == uid && ucred.gid == gid);

	ASSERT_SUCC(close(sk_accepted_new));
}

bool is_groups_equal(gid_t *g1, gid_t *g2, int groups)
{
	for (int i = 0; i < groups; i++) {
		if (g1[i] != g2[i]) {
			return false;
		}
	}
	return true;
}

FN_TEST(peer_groups)
{
	int groups = ASSERT_SUCC(getgroups(0, NULL));
	gid_t *buffer = (gid_t *)malloc(groups * sizeof(gid_t));
	ASSERT_SUCC(getgroups(groups, buffer));

	ASSERT_ERRNO(setsockopt(sk_unbound, SOL_SOCKET, SO_PEERGROUPS, buffer,
				groups),
		     EINVAL);

	gid_t small_buffer[1];
	socklen_t buffer_len = 1;

	ASSERT_ERRNO(getsockopt(sk_tcp, SOL_SOCKET, SO_PEERGROUPS, small_buffer,
				&buffer_len),
		     ENODATA);
	ASSERT_ERRNO(getsockopt(sk_unbound, SOL_SOCKET, SO_PEERGROUPS,
				small_buffer, &buffer_len),
		     ENODATA);
	buffer_len = 1;
	ASSERT_ERRNO(getsockopt(sk_listen, SOL_SOCKET, SO_PEERGROUPS,
				small_buffer, &buffer_len),
		     ERANGE);
	buffer_len = 1;
	ASSERT_ERRNO(getsockopt(sk_accepted, SOL_SOCKET, SO_PEERGROUPS,
				small_buffer, &buffer_len),
		     ERANGE);

	gid_t big_buffer[100];

	buffer_len = sizeof(big_buffer);
	ASSERT_RES(getsockopt(sk_listen, SOL_SOCKET, SO_PEERGROUPS, big_buffer,
			      &buffer_len),
		   buffer_len == groups * sizeof(gid_t) &&
			   is_groups_equal(big_buffer, buffer, groups));

	buffer_len = sizeof(big_buffer);
	ASSERT_ERRNO(getsockopt(sk_connected, SOL_SOCKET, SO_PEERGROUPS, NULL,
				&buffer_len),
		     EFAULT);

	buffer_len = sizeof(big_buffer);
	ASSERT_RES(getsockopt(sk_connected, SOL_SOCKET, SO_PEERGROUPS,
			      big_buffer, &buffer_len),
		   buffer_len == groups * sizeof(gid_t) &&
			   is_groups_equal(big_buffer, buffer, groups));

	int fildes[2];

	buffer_len = sizeof(big_buffer);
	ASSERT_SUCC(socketpair(PF_UNIX, SOCK_STREAM, 0, fildes));
	ASSERT_RES(getsockopt(fildes[0], SOL_SOCKET, SO_PEERGROUPS, big_buffer,
			      &buffer_len),
		   buffer_len == groups * sizeof(gid_t) &&
			   is_groups_equal(big_buffer, buffer, groups));

	ASSERT_SUCC(close(fildes[0]));
	ASSERT_SUCC(close(fildes[1]));
	free(buffer);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sk_unbound));
	ASSERT_SUCC(close(sk_listen));
	ASSERT_SUCC(close(sk_accepted));
	ASSERT_SUCC(close(sk_connected));
	ASSERT_SUCC(close(sk_tcp));
	ASSERT_SUCC(unlink(addr.sun_path));
}
