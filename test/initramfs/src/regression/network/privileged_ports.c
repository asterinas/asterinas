// SPDX-License-Identifier: MPL-2.0

#include <unistd.h>
#include <netinet/ip.h>
#include <arpa/inet.h>

#include "../common/test.h"

static struct sockaddr_in sk_addr;

FN_BEFORE_ALL(init)
{
	// This does not always work, but it is the most simple way
	// to drop the `CAP_NET_BIND_SERVICE` capability in common cases.
	if (getuid() == 0)
		ASSERT_SUCC(setuid(65534));

	sk_addr.sin_family = AF_INET;
	ASSERT(inet_aton("127.0.0.1", &sk_addr.sin_addr) == 1);
}

FN_TEST(tcp_privileged_ports)
{
	int sk;

	sk = ASSERT_SUCC(socket(PF_INET, SOCK_STREAM, 0));

	sk_addr.sin_port = htons(1023);
	ASSERT_ERRNO(bind(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)),
		     EACCES);

	sk_addr.sin_port = htons(1024);
	ASSERT_SUCC(bind(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	ASSERT_SUCC(close(sk));
}

FN_TEST(udp_privileged_ports)
{
	int sk;

	sk = ASSERT_SUCC(socket(PF_INET, SOCK_DGRAM, 0));

	sk_addr.sin_port = htons(1023);
	ASSERT_ERRNO(bind(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)),
		     EACCES);

	sk_addr.sin_port = htons(1024);
	ASSERT_SUCC(bind(sk, (struct sockaddr *)&sk_addr, sizeof(sk_addr)));

	ASSERT_SUCC(close(sk));
}

FN_TEST(unprivileged_bind_port_zero)
{
	const int types[] = { SOCK_STREAM, SOCK_DGRAM };

	for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
		struct sockaddr_in addr = sk_addr;
		socklen_t len = sizeof(addr);
		int sk = ASSERT_SUCC(socket(PF_INET, types[i], 0));

		// Port zero requests an ephemeral port, even without privileges.
		addr.sin_port = 0;
		ASSERT_SUCC(bind(sk, (struct sockaddr *)&addr, sizeof(addr)));
		ASSERT_RES(getsockname(sk, (struct sockaddr *)&addr, &len),
			   ntohs(addr.sin_port) >= 1024);
		ASSERT_SUCC(close(sk));
	}
}
