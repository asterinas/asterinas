// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <poll.h>
#include <pty.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <unistd.h>

#include "../../common/test.h"

#define NCCS2 19

struct termios2 {
	tcflag_t c_iflag;
	tcflag_t c_oflag;
	tcflag_t c_cflag;
	tcflag_t c_lflag;
	cc_t c_line;
	cc_t c_cc[NCCS2];
	speed_t c_ispeed;
	speed_t c_ospeed;
};

static int master;
static int slave;

FN_BEFORE_ALL(open_pty)
{
	ASSERT_SUCC(openpty(&master, &slave, NULL, NULL, NULL));
}

FN_TEST(set_termios_via_master)
{
	struct termios2 termios;
	struct termios2 observed;

	ASSERT_SUCC(ioctl(master, TCGETS2, &termios));
	termios.c_lflag &= ~ECHO;
	termios.c_cc[VMIN] = 2;
	termios.c_cc[VTIME] = 3;
	ASSERT_SUCC(ioctl(master, TCSETS2, &termios));
	ASSERT_RES(ioctl(slave, TCGETS2, &observed),
		   observed.c_lflag == termios.c_lflag &&
			   observed.c_cc[VMIN] == termios.c_cc[VMIN] &&
			   observed.c_cc[VTIME] == termios.c_cc[VTIME]);
}

FN_TEST(set_termios_wait_via_master)
{
	struct termios2 termios;
	struct termios2 observed;

	ASSERT_SUCC(ioctl(master, TCGETS2, &termios));
	termios.c_lflag |= ECHO;
	termios.c_cc[VMIN] = 4;
	termios.c_cc[VTIME] = 5;
	ASSERT_SUCC(ioctl(master, TCSETSW2, &termios));
	ASSERT_RES(ioctl(slave, TCGETS2, &observed),
		   observed.c_lflag == termios.c_lflag &&
			   observed.c_cc[VMIN] == termios.c_cc[VMIN] &&
			   observed.c_cc[VTIME] == termios.c_cc[VTIME]);
}

FN_TEST(flush_pending_input)
{
	struct termios2 termios;
	struct pollfd pfd = {
		.fd = slave,
		.events = POLLIN,
	};
	int bytes;

	ASSERT_SUCC(write(master, "discard\n", 8));
	ASSERT_RES(poll(&pfd, 1, -1), pfd.revents == POLLIN);
	ASSERT_RES(ioctl(slave, FIONREAD, &bytes), bytes == 8);
	ASSERT_SUCC(ioctl(master, TCGETS2, &termios));
	ASSERT_SUCC(ioctl(master, TCSETSF2, &termios));
	ASSERT_RES(ioctl(slave, FIONREAD, &bytes), bytes == 0);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(master));
	ASSERT_SUCC(close(slave));
}
