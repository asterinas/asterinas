// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <unistd.h>
#include <fcntl.h>
#include <termios.h>
#include <pty.h>
#include <poll.h>
#include "../../common/test.h"

int master;
int slave;
char slave_name[256];

#define POLL_EVENTS (POLLIN | POLLOUT | POLLRDHUP | POLLPRI | POLLRDNORM)

void open_and_set_slave_raw_mode()
{
	memset(slave_name, 0, sizeof(slave_name));
	ASSERT_SUCC(openpty(&master, &slave, slave_name, NULL, NULL));
	struct termios term;
	ASSERT_SUCC(tcgetattr(slave, &term));
	term.c_lflag &= ~(ICANON | ECHO);
	term.c_cc[VMIN] = 1;
	term.c_cc[VTIME] = 0;
	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));
}

FN_TEST(dup_then_closed)
{
	open_and_set_slave_raw_mode();

	char buf[1] = { 'a' };

	int dupped_master = ASSERT_SUCC(dup(master));
	int dupped_slave = ASSERT_SUCC(dup(slave));
	ASSERT_SUCC(close(master));
	ASSERT_SUCC(close(slave));

	ASSERT_SUCC(write(dupped_master, buf, sizeof(buf)));
	ASSERT_SUCC(write(dupped_slave, buf, sizeof(buf)));
	struct pollfd in_pfd = { .fd = dupped_master, .events = POLLIN };
	ASSERT_RES(poll(&in_pfd, 1, -1), in_pfd.revents == POLLIN);
	in_pfd.fd = dupped_slave;
	ASSERT_RES(poll(&in_pfd, 1, -1), in_pfd.revents == POLLIN);

	ASSERT_RES(read(dupped_master, buf, sizeof(buf)),
		   _ret == 1 && buf[0] == 'a');
	ASSERT_RES(read(dupped_slave, buf, sizeof(buf)),
		   _ret == 1 && buf[0] == 'a');

	ASSERT_SUCC(close(dupped_master));
	ASSERT_SUCC(close(dupped_slave));
}

FN_TEST(close_slave)
{
	open_and_set_slave_raw_mode();

	char buf[1] = { 'b' };
	int bytes;
	struct pollfd pfd = { .fd = master, .events = POLL_EVENTS };

	ASSERT_SUCC(write(slave, buf, sizeof(buf)));
	struct pollfd in_pfd = { .fd = master, .events = POLLIN };
	ASSERT_RES(poll(&in_pfd, 1, -1), in_pfd.revents == POLLIN);

	ASSERT_SUCC(close(slave));

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLOUT | POLLHUP | POLLRDNORM));
	ASSERT_RES(ioctl(master, FIONREAD, &bytes), bytes == 1);
	ASSERT_RES(read(master, buf, sizeof(buf)), _ret == 1 && buf[0] == 'b');

	ASSERT_RES(poll(&pfd, 1, -1), pfd.revents == (POLLOUT | POLLHUP));
	ASSERT_RES(ioctl(master, FIONREAD, &bytes), bytes == 0);
	ASSERT_ERRNO(read(master, buf, sizeof(buf)), EIO);
	ASSERT_RES(read(master, buf, 0), _ret == 0);
	ASSERT_RES(write(master, buf, sizeof(buf)), _ret == 1);

	ASSERT_SUCC(close(master));
}

FN_TEST(unlink_slave)
{
	open_and_set_slave_raw_mode();

	ASSERT_ERRNO(unlink(slave_name), EPERM);
	ASSERT_SUCC(close(slave));
	ASSERT_ERRNO(unlink(slave_name), EPERM);

	ASSERT_SUCC(close(master));

	ASSERT_ERRNO(unlink(slave_name), ENOENT);
}

FN_TEST(close_master)
{
	open_and_set_slave_raw_mode();

	char buf[1] = { 'c' };
	int bytes;
	struct pollfd pfd = { .fd = slave, .events = POLL_EVENTS };

	ASSERT_SUCC(write(master, buf, sizeof(buf)));
	struct pollfd in_pfd = { .fd = slave, .events = POLLIN };
	ASSERT_RES(poll(&in_pfd, 1, -1), in_pfd.revents == POLLIN);

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDNORM));
	ASSERT_RES(ioctl(slave, FIONREAD, &bytes), bytes == 1);

	ASSERT_SUCC(close(master));
	ASSERT_ERRNO(unlink(slave_name), ENOENT);

	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents ==
			   (POLLIN | POLLOUT | POLLERR | POLLHUP | POLLRDNORM));
	ASSERT_ERRNO(ioctl(slave, FIONREAD, &bytes), EIO);
	ASSERT_RES(read(slave, buf, sizeof(buf)), _ret == 0);
	ASSERT_ERRNO(write(slave, buf, sizeof(buf)), EIO);
	ASSERT_ERRNO(write(slave, buf, 0), EIO);

	ASSERT_SUCC(close(slave));
}

FN_TEST(reopen_slave_after_close)
{
	open_and_set_slave_raw_mode();

	char buf[1] = { 'd' };
	int bytes;
	struct pollfd pfd = { .fd = master, .events = POLL_EVENTS };
	struct pollfd in_pfd = { .events = POLLIN };

	ASSERT_SUCC(close(slave));

	ASSERT_RES(write(master, buf, sizeof(buf)), _ret == 1);

	slave = ASSERT_SUCC(open(slave_name, O_RDWR));
	int slave2 = ASSERT_SUCC(open(slave_name, O_RDWR));

	in_pfd.fd = slave2;
	ASSERT_RES(poll(&in_pfd, 1, -1), in_pfd.revents == POLLIN);
	ASSERT_RES(ioctl(slave2, FIONREAD, &bytes), bytes == 1);
	ASSERT_RES(read(slave, buf, sizeof(buf)), _ret == 1 && buf[0] == 'd');
	ASSERT_RES(ioctl(slave, FIONREAD, &bytes), bytes == 0);

	ASSERT_SUCC(write(slave2, buf, sizeof(buf)));
	in_pfd.fd = master;
	ASSERT_RES(poll(&in_pfd, 1, -1), in_pfd.revents == POLLIN);
	ASSERT_RES(poll(&pfd, 1, -1),
		   pfd.revents == (POLLIN | POLLOUT | POLLRDNORM));
	ASSERT_RES(ioctl(master, FIONREAD, &bytes), bytes == 1);
	ASSERT_RES(read(master, buf, sizeof(buf)), _ret == 1 && buf[0] == 'd');

	ASSERT_SUCC(write(master, buf, sizeof(buf)));
	in_pfd.fd = slave;
	ASSERT_RES(poll(&in_pfd, 1, -1), in_pfd.revents == POLLIN);

	ASSERT_RES(ioctl(slave, FIONREAD, &bytes), bytes == 1);
	ASSERT_RES(ioctl(slave2, FIONREAD, &bytes), bytes == 1);
	ASSERT_RES(read(slave2, buf, sizeof(buf)), _ret == 1 && buf[0] == 'd');
	ASSERT_RES(ioctl(slave, FIONREAD, &bytes), bytes == 0);
	ASSERT_RES(ioctl(slave2, FIONREAD, &bytes), bytes == 0);

	ASSERT_SUCC(close(master));
	ASSERT_SUCC(close(slave));
	ASSERT_SUCC(close(slave2));
}
