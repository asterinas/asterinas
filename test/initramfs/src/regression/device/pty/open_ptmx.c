// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <fcntl.h>
#include <termios.h>
#include <pty.h>
#include <poll.h>
#include <sys/wait.h>
#include "../../common/test.h"

#define DEV_PTMX "/dev/ptmx"

int master;
int slave = -1;
static bool input_queued;
char slave_name[128];

FN_BEFORE_ALL(open_ptmx)
{
	master = ASSERT_SUCC(open(DEV_PTMX, O_RDWR));
	int slave_index;
	ASSERT_SUCC(ioctl(master, TIOCGPTN, &slave_index));
	memset(slave_name, 0, sizeof(slave_name));
	sprintf(slave_name, "/dev/pts/%d", slave_index);
}

FN_TEST(read_write_before_open_slave)
{
	// Set master nonblocking mode
	int flags = ASSERT_SUCC(fcntl(master, F_GETFL, 0));
	ASSERT_SUCC(fcntl(master, F_SETFL, flags | O_NONBLOCK));

	char buf[1] = { 'a' };
	ASSERT_ERRNO(read(master, buf, sizeof(buf)), EAGAIN);
	ASSERT_RES(write(master, buf, 1), _ret == 1);
	input_queued = true;
}

FN_TEST(clear_lock_and_open_slave)
{
	ASSERT_ERRNO(open(slave_name, O_RDWR), EIO);
	ASSERT_ERRNO(ioctl(master, TIOCGPTPEER, NULL), EIO);

	// Unlock pty lock
	int lock;
	ASSERT_RES(ioctl(master, TIOCGPTLCK, &lock), lock == 1);
	lock = 0;
	ASSERT_SUCC(ioctl(master, TIOCSPTLCK, &lock));
	ASSERT_RES(ioctl(master, TIOCGPTLCK, &lock), lock == 0);

	slave = ASSERT_SUCC(open(slave_name, O_RDWR));
	int tmp_sfd = ASSERT_SUCC(ioctl(master, TIOCGPTPEER, NULL));
	ASSERT_SUCC(close(tmp_sfd));
}

FN_TEST(open_slave_with_flags)
{
	// A replacement worker starts with a new, locked master.
	if (slave < 0) {
		int lock = 0;
		ASSERT_SUCC(ioctl(master, TIOCSPTLCK, &lock));
	}

	int peer =
		ASSERT_SUCC(ioctl(master, TIOCGPTPEER, O_WRONLY | O_CLOEXEC));
	ASSERT_RES(fcntl(peer, F_GETFL), (_ret & O_ACCMODE) == O_WRONLY);
	ASSERT_RES(fcntl(peer, F_GETFD), (_ret & FD_CLOEXEC) != 0);
	ASSERT_SUCC(close(peer));
}

FN_TEST(read_write)
{
	// A replacement master has no byte queued before the slave was opened.
	SKIP_TEST_IF(!input_queued);

	// Set master blocking mode
	int flags = ASSERT_SUCC(fcntl(master, F_GETFL, 0));
	ASSERT_SUCC(fcntl(master, F_SETFL, flags & (~O_NONBLOCK)));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		char buf[1] = { 0 };
		ASSERT_RES(read(master, buf, sizeof(buf)),
			   _ret == 1 && buf[0] == 'a');
		exit(EXIT_SUCCESS);
	}

	// Set slave raw mode
	struct termios term;
	ASSERT_SUCC(tcgetattr(slave, &term));
	term.c_lflag &= ~(ICANON | ECHO);
	term.c_cc[VMIN] = 1;
	term.c_cc[VTIME] = 0;
	ASSERT_SUCC(tcsetattr(slave, TCSANOW, &term));

	// Read the byte master has written.
	char buf[1] = { 0 };
	ASSERT_RES(read(slave, buf, sizeof(buf)), _ret == 1 && buf[0] == 'a');

	ASSERT_SUCC(write(slave, buf, sizeof(buf)));

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(master));
	if (slave >= 0)
		ASSERT_SUCC(close(slave));
}
