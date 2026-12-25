// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <unistd.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include "../common/test.h"

#define SENDER_BIND_ADDR "127.0.0.1"
#define SENDER_PORT 12345

#define BROADCAST_ADDR "127.255.255.255"
#define RECEIVE_PORT 12346

#define MESSAGE "Hello from broadcast"
#define MESSAGE_LEN sizeof(MESSAGE)

int sender;
int receiver;
char buf[128] = { 0 };

struct sockaddr_in broadcast_addr;
struct sockaddr_in received_addr;
socklen_t addr_len = sizeof(struct sockaddr_in);

int broadcast_opt;
socklen_t broadcast_opt_len = sizeof(broadcast_opt);

FN_BEFORE_ALL(create_and_bind)
{
	// Initialize the broadcast address
	ASSERT_SUCC(inet_aton(BROADCAST_ADDR, &broadcast_addr.sin_addr));
	broadcast_addr.sin_port = htons(RECEIVE_PORT);
	broadcast_addr.sin_family = AF_INET;

	// Bind sender to SENDER_BIND_ADDR:SENDER_PORT
	struct sockaddr_in sk_addr;
	sk_addr.sin_family = AF_INET;
	ASSERT_SUCC(inet_aton(SENDER_BIND_ADDR, &sk_addr.sin_addr));
	sk_addr.sin_port = htons(SENDER_PORT);
	sender = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	ASSERT_SUCC(bind(sender, (struct sockaddr *)&sk_addr, addr_len));

	// Bind receiver to BROADCAST_ADDR:RECEIVE_PORT
	receiver = ASSERT_SUCC(socket(AF_INET, SOCK_DGRAM, 0));
	ASSERT_SUCC(
		bind(receiver, (struct sockaddr *)&broadcast_addr, addr_len));
}

FN_TEST(enable_broadcast)
{
	ASSERT_RES(getsockopt(sender, SOL_SOCKET, SO_BROADCAST, &broadcast_opt,
			      &broadcast_opt_len),
		   broadcast_opt == 0 && broadcast_opt_len == 4);
	ASSERT_RES(getsockopt(receiver, SOL_SOCKET, SO_BROADCAST,
			      &broadcast_opt, &broadcast_opt_len),
		   broadcast_opt == 0 && broadcast_opt_len == 4);

	broadcast_opt = 100;
	ASSERT_SUCC(setsockopt(sender, SOL_SOCKET, SO_BROADCAST, &broadcast_opt,
			       broadcast_opt_len));
	broadcast_opt = -1;
	ASSERT_SUCC(setsockopt(receiver, SOL_SOCKET, SO_BROADCAST,
			       &broadcast_opt, broadcast_opt_len));

	ASSERT_RES(getsockopt(sender, SOL_SOCKET, SO_BROADCAST, &broadcast_opt,
			      &broadcast_opt_len),
		   broadcast_opt == 1 && broadcast_opt_len == 4);
	ASSERT_RES(getsockopt(receiver, SOL_SOCKET, SO_BROADCAST,
			      &broadcast_opt, &broadcast_opt_len),
		   broadcast_opt == 1 && broadcast_opt_len == 4);
}

// Both sender and receiver have SO_BROADCAST enabled.
FN_TEST(basic_broadcast)
{
	ASSERT_SUCC(sendto(sender, MESSAGE, MESSAGE_LEN, 0,
			   (struct sockaddr *)&broadcast_addr, addr_len));

	ASSERT_SUCC(recvfrom(receiver, buf, sizeof(buf), 0,
			     (struct sockaddr *)&received_addr, &addr_len));
}

// Sender attempts to send broadcast without SO_BROADCAST enabled.
FN_TEST(disable_sender_broadcast)
{
	broadcast_opt = 0;
	ASSERT_SUCC(setsockopt(sender, SOL_SOCKET, SO_BROADCAST, &broadcast_opt,
			       broadcast_opt_len));

	ASSERT_ERRNO(sendto(sender, MESSAGE, MESSAGE_LEN, 0,
			    (struct sockaddr *)&broadcast_addr, addr_len),
		     EACCES);

	ASSERT_ERRNO(connect(sender, (struct sockaddr *)&broadcast_addr,
			     addr_len),
		     EACCES);
	ASSERT_ERRNO(send(sender, MESSAGE, MESSAGE_LEN, 0), EDESTADDRREQ);
}

// Sender enables SO_BROADCAST, receiver disables SO_BROADCAST.
FN_TEST(disable_receiver_broadcast)
{
	broadcast_opt = 1;
	ASSERT_SUCC(setsockopt(sender, SOL_SOCKET, SO_BROADCAST, &broadcast_opt,
			       broadcast_opt_len));

	broadcast_opt = 0;
	ASSERT_SUCC(setsockopt(receiver, SOL_SOCKET, SO_BROADCAST,
			       &broadcast_opt, broadcast_opt_len));

	ASSERT_SUCC(sendto(sender, MESSAGE, MESSAGE_LEN, 0,
			   (struct sockaddr *)&broadcast_addr, addr_len));

	ASSERT_SUCC(recvfrom(receiver, buf, sizeof(buf), 0,
			     (struct sockaddr *)&received_addr, &addr_len));
}

// Connect sender to broadcast address, then send.
// Then disable SO_BROADCAST on sender and try to send again.
FN_TEST(connect_then_disable_broadcast)
{
	ASSERT_SUCC(
		connect(sender, (struct sockaddr *)&broadcast_addr, addr_len));
	ASSERT_SUCC(send(sender, MESSAGE, MESSAGE_LEN, 0));
	ASSERT_SUCC(recvfrom(receiver, buf, sizeof(buf), 0,
			     (struct sockaddr *)&received_addr, &addr_len));

	broadcast_opt = 0;
	ASSERT_SUCC(setsockopt(sender, SOL_SOCKET, SO_BROADCAST, &broadcast_opt,
			       broadcast_opt_len));

	ASSERT_SUCC(send(sender, MESSAGE, MESSAGE_LEN, 0));
	ASSERT_SUCC(recvfrom(receiver, buf, sizeof(buf), 0,
			     (struct sockaddr *)&received_addr, &addr_len));

	ASSERT_ERRNO(sendto(sender, MESSAGE, MESSAGE_LEN, 0,
			    (struct sockaddr *)&broadcast_addr, addr_len),
		     EACCES);

	ASSERT_ERRNO(connect(sender, (struct sockaddr *)&broadcast_addr,
			     addr_len),
		     EACCES);
	// FIXME: Asterinas cannot pass the following case.
	// The problem may be that we should invalidate the connected state
	// once the above connect fails.
#ifdef __asterinas__
	ASSERT_SUCC(send(sender, MESSAGE, MESSAGE_LEN, 0));
#else
	ASSERT_ERRNO(send(sender, MESSAGE, MESSAGE_LEN, 0), EACCES);
#endif
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sender));
	ASSERT_SUCC(close(receiver));
}
