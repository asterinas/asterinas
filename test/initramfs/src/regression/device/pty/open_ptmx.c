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

static void unlock_slave(int master)
{
	int lock = 0;
	ASSERT_SUCC(ioctl(master, TIOCSPTLCK, &lock));
}

FN_TEST(clear_lock_and_open_slave)
{
	int master = ASSERT_SUCC(open(DEV_PTMX, O_RDWR));
	int slave_index;
	ASSERT_SUCC(ioctl(master, TIOCGPTN, &slave_index));
	char slave_name[128];
	snprintf(slave_name, sizeof(slave_name), "/dev/pts/%d", slave_index);

	ASSERT_ERRNO(open(slave_name, O_RDWR), EIO);
	ASSERT_ERRNO(ioctl(master, TIOCGPTPEER, NULL), EIO);

	int lock;
	ASSERT_RES(ioctl(master, TIOCGPTLCK, &lock), lock == 1);
	unlock_slave(master);
	ASSERT_RES(ioctl(master, TIOCGPTLCK, &lock), lock == 0);

	int slave = ASSERT_SUCC(open(slave_name, O_RDWR));
	int tmp_sfd = ASSERT_SUCC(ioctl(master, TIOCGPTPEER, NULL));
	ASSERT_SUCC(close(tmp_sfd));
	ASSERT_SUCC(close(slave));
	ASSERT_SUCC(close(master));
}

FN_TEST(open_slave_with_flags)
{
	int master = ASSERT_SUCC(open(DEV_PTMX, O_RDWR));
	unlock_slave(master);

	int peer =
		ASSERT_SUCC(ioctl(master, TIOCGPTPEER, O_WRONLY | O_CLOEXEC));
	ASSERT_RES(fcntl(peer, F_GETFL), (_ret & O_ACCMODE) == O_WRONLY);
	ASSERT_RES(fcntl(peer, F_GETFD), (_ret & FD_CLOEXEC) != 0);
	ASSERT_SUCC(close(peer));
	ASSERT_SUCC(close(master));
}

FN_TEST(read_write_before_open_slave)
{
	int master = ASSERT_SUCC(open(DEV_PTMX, O_RDWR | O_NONBLOCK));
	char buf[1];
	ASSERT_ERRNO(read(master, buf, 1), EAGAIN);

	// Disable echo before the first write so the master cannot
	// mistake its own input for the slave's reply.
	struct termios term;
	ASSERT_SUCC(tcgetattr(master, &term));
	term.c_lflag &= ~(ICANON | ECHO);
	term.c_cc[VMIN] = 1;
	term.c_cc[VTIME] = 0;
	ASSERT_SUCC(tcsetattr(master, TCSANOW, &term));

	ASSERT_RES(write(master, "a", 1), _ret == 1);

	unlock_slave(master);
	int slave = ASSERT_SUCC(ioctl(master, TIOCGPTPEER, O_RDWR));
	int flags = ASSERT_SUCC(fcntl(master, F_GETFL, 0));
	ASSERT_SUCC(fcntl(master, F_SETFL, flags & ~O_NONBLOCK));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		ASSERT_RES(read(master, buf, sizeof(buf)),
			   _ret == 1 && buf[0] == 'b');
		_exit(EXIT_SUCCESS);
	}

	// The slave must receive the byte queued before it was opened.
	ASSERT_RES(read(slave, buf, sizeof(buf)), _ret == 1 && buf[0] == 'a');

	ASSERT_RES(write(slave, "b", 1), _ret == 1);

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);

	ASSERT_SUCC(close(slave));
	ASSERT_SUCC(close(master));
}
