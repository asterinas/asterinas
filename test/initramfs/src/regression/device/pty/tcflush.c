// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <fcntl.h>
#include <termios.h>
#include <pty.h>
#include <poll.h>
#include "../../common/test.h"

int master;
int slave;

FN_SETUP(setup)
{
	CHECK(openpty(&master, &slave, NULL, NULL, NULL));

	struct termios term;
	CHECK(tcgetattr(slave, &term));
	term.c_lflag &= ~(ICANON | ECHO);
	term.c_cc[VMIN] = 1;
	term.c_cc[VTIME] = 0;
	CHECK(tcsetattr(slave, TCSANOW, &term));

	// Use non-blocking I/O so that reads on flushed queues fail with `EAGAIN`
	// instead of blocking forever.
	int flags = CHECK_WITH(fcntl(master, F_GETFL), _ret >= 0);
	CHECK(fcntl(master, F_SETFL, flags | O_NONBLOCK));
	flags = CHECK_WITH(fcntl(slave, F_GETFL), _ret >= 0);
	CHECK(fcntl(slave, F_SETFL, flags | O_NONBLOCK));
}
END_SETUP()

FN_TEST(tcflush_discards_pending_input)
{
	char buf[16] = { 0 };
	struct pollfd pfd = { .fd = slave, .events = POLLIN };

	TEST_SUCC(write(master, "hello", 5));
	TEST_RES(poll(&pfd, 1, 0), pfd.revents & POLLIN);

	TEST_SUCC(tcflush(slave, TCIFLUSH));
	TEST_RES(poll(&pfd, 1, 0), !(pfd.revents & POLLIN));
	TEST_ERRNO(read(slave, buf, sizeof(buf)), EAGAIN);

	TEST_SUCC(write(master, "hello", 5));
	TEST_SUCC(ioctl(slave, TCFLSH, TCIFLUSH));
	TEST_ERRNO(read(slave, buf, sizeof(buf)), EAGAIN);

	TEST_SUCC(write(slave, "world", 5));
	TEST_SUCC(tcflush(master, TCIFLUSH));
	TEST_ERRNO(read(master, buf, sizeof(buf)), EAGAIN);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(close(master));
	CHECK(close(slave));
}
END_SETUP()
