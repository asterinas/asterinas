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
struct pollfd pfd;

#define POLL_EVENTS (POLLIN | POLLOUT | POLLRDHUP | POLLPRI | POLLRDNORM)

FN_BEFORE_ALL(init)
{
	ASSERT_SUCC(openpty(&master, &slave, NULL, NULL, NULL));

	struct termios term;
	ASSERT_SUCC(tcgetattr(slave, &term));

	// Disable canonical mode and echoing.
	term.c_lflag &= ~(ICANON | ECHO);

	term.c_cc[VMIN] = 1;
	term.c_cc[VTIME] = 0;

	// Enable software flow control (IXON) and set start/stop characters.
	term.c_iflag |= IXON;
	term.c_cc[VSTOP] = '\023';
	term.c_cc[VSTART] = '\021';

	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));

	pfd.fd = master;
	pfd.events = POLL_EVENTS;
}

FN_TEST(set_get_packet_mode)
{
	int packet_mode;
	ASSERT_RES(ioctl(master, TIOCGPKT, &packet_mode), packet_mode == 0);
	ASSERT_ERRNO(ioctl(slave, TIOCGPKT, &packet_mode), ENOTTY);

	packet_mode = 1;
	ASSERT_SUCC(ioctl(master, TIOCPKT, &packet_mode));
	ASSERT_ERRNO(ioctl(slave, TIOCPKT, &packet_mode), ENOTTY);

	ASSERT_RES(ioctl(master, TIOCGPKT, &packet_mode), packet_mode == 1);
	ASSERT_ERRNO(ioctl(slave, TIOCGPKT, &packet_mode), ENOTTY);
}

FN_TEST(read_write)
{
	char buf[1] = { 'a' };
	ASSERT_SUCC(write(master, buf, sizeof(buf)));
	char read_buf[128] = { 0 };
	ASSERT_RES(read(slave, read_buf, sizeof(read_buf)), _ret == 1);
	ASSERT_SUCC(write(slave, buf, sizeof(buf)));

	ASSERT_RES(read(master, read_buf, 1), _ret == 1 && read_buf[0] == 0);
	ASSERT_RES(read(master, read_buf, 1), _ret == 1 && read_buf[0] == 0);
	ASSERT_RES(read(master, read_buf, sizeof(read_buf)),
		   _ret == 2 && read_buf[0] == 0 && read_buf[1] == 'a');
}

FN_TEST(pkt_ioctl)
{
	// Changing the EXTPROC flag on the slave (either setting or unsetting)
	// should generate a TIOCPKT_IOCTL control packet on the master.

	struct termios term;
	ASSERT_SUCC(tcgetattr(slave, &term));
	term.c_lflag |= EXTPROC;
	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLPRI | POLLOUT | POLLRDNORM));

	char read_buf[128] = { 0 };
	ASSERT_RES(read(master, read_buf, sizeof(read_buf)),
		   _ret == 1 && read_buf[0] == TIOCPKT_IOCTL);

	ASSERT_SUCC(tcgetattr(slave, &term));
	term.c_lflag &= ~EXTPROC;
	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));

	char buf[1] = { 'a' };
	ASSERT_SUCC(write(slave, buf, sizeof(buf)));
	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLPRI | POLLOUT | POLLRDNORM));

	ASSERT_RES(read(master, read_buf, sizeof(read_buf)),
		   _ret == 1 && read_buf[0] == TIOCPKT_IOCTL);
	ASSERT_RES(read(master, read_buf, sizeof(read_buf)),
		   _ret == 2 && read_buf[0] == 0 && read_buf[1] == 'a');
}

FN_TEST(pkt_nostop)
{
	// Disabling IXON on the slave should generate a TIOCPKT_NOSTOP packet.

	struct termios term;
	ASSERT_SUCC(tcgetattr(slave, &term));
	term.c_iflag &= ~IXON;
	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLPRI | POLLOUT | POLLRDNORM));

	char buf[1] = { 'a' };
	ASSERT_SUCC(write(slave, buf, sizeof(buf)));
	char read_buf[128] = { 0 };
	ASSERT_RES(read(master, read_buf, sizeof(read_buf)),
		   _ret == 1 && read_buf[0] == TIOCPKT_NOSTOP);

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDNORM));
	ASSERT_RES(read(master, read_buf, sizeof(read_buf)),
		   _ret == 2 && read_buf[1] == 'a');
}

FN_TEST(pkt_dostop)
{
	// Enabling IXON on the slave should generate a TIOCPKT_DOSTOP packet.

	struct termios term;
	ASSERT_SUCC(tcgetattr(slave, &term));
	term.c_iflag |= IXON;
	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLPRI | POLLOUT | POLLRDNORM));

	char read_buf[128] = { 0 };
	ASSERT_RES(read(master, read_buf, sizeof(read_buf)),
		   _ret == 1 && read_buf[0] == TIOCPKT_DOSTOP);
}

FN_TEST(close_and_reopen_slave)
{
	// Closing the pty slave will not reset the packet status.

	struct termios term;
	ASSERT_SUCC(tcgetattr(slave, &term));
	term.c_lflag |= EXTPROC;
	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLPRI | POLLOUT | POLLRDNORM));

	ASSERT_SUCC(close(slave));

	int packet_mode;
	ASSERT_RES(ioctl(master, TIOCGPKT, &packet_mode), packet_mode == 1);

	slave = ASSERT_SUCC(ioctl(master, TIOCGPTPEER, NULL));
	ASSERT_RES(ioctl(master, TIOCGPKT, &packet_mode), packet_mode == 1);

	char buf[128];
	ASSERT_RES(read(master, buf, sizeof(buf)),
		   _ret == 1 && buf[0] == TIOCPKT_IOCTL);
}

FN_TEST(no_data_read)
{
	int flags = ASSERT_SUCC(fcntl(master, F_GETFL, 0));
	ASSERT_SUCC(fcntl(master, F_SETFL, flags | O_NONBLOCK));

	char buf[1];
	ASSERT_ERRNO(read(master, buf, 1), EAGAIN);
	ASSERT_SUCC(close(slave));
	ASSERT_ERRNO(read(master, buf, 1), EIO);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(master));
}
