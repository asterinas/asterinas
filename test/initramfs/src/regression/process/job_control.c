// SPDX-License-Identifier: MPL-2.0

#include <pty.h>
#include <signal.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include "../common/test.h"

static pid_t sid, child_pid;
static int master, slave;

FN_BEFORE_ALL(setup)
{
	ASSERT_SUCC(openpty(&master, &slave, NULL, NULL, NULL));
	sid = ASSERT_SUCC(setsid());

	ASSERT(signal(SIGHUP, SIG_IGN) != SIG_ERR);
	ASSERT(signal(SIGTTIN, SIG_IGN) != SIG_ERR);

	// TODO: We should forbid some TTY operations (e.g., `TIOCSPGRP`) if
	// the `SIGTTOU` signal is not blocked or ignored and the current
	// process is not in the foreground process group. However, this is
	// not currently implemented in Asterinas yet.
	ASSERT(signal(SIGTTOU, SIG_IGN) != SIG_ERR);
}

enum roles { NONLEADER_ONLY, BOTH_ROLES };

// Both processes can change the terminal's foreground group.
// Hold the child at the pipe until the leader finishes its checks.
static void run_with_nonleader(enum roles roles, void (*check)(void))
{
	int start[2];

	ASSERT_SUCC(pipe(start));
	child_pid = ASSERT_SUCC(fork());
	if (child_pid == 0) {
		child_pid = getpid();
		ASSERT_SUCC(close(start[1]));

		char token;
		ASSERT_RES(read(start[0], &token, 1), _ret == 1);
		ASSERT_SUCC(close(start[0]));
		check();
		_exit(EXIT_SUCCESS);
	}

	ASSERT_SUCC(close(start[0]));
	// TODO: Support `TIOCSPGRP` with a PID as Linux does.
	// For now, make the child's PID a process group ID as well.
	// See <https://elixir.bootlin.com/linux/v6.14.5/source/drivers/tty/tty_jobctrl.c#L434-L453>.
	ASSERT_SUCC(setpgid(child_pid, child_pid));
	if (roles == BOTH_ROLES)
		check();
	ASSERT_RES(write(start[1], "x", 1), _ret == 1);
	ASSERT_SUCC(close(start[1]));
	ASSERT(wait_for_child_success(child_pid));
}

static void check_unrelated_tty(void)
{
	pid_t arg;

	// Operate on the controlling session

	ASSERT_ERRNO(ioctl(master, TIOCNOTTY), ENOTTY);
	ASSERT_ERRNO(ioctl(slave, TIOCNOTTY), ENOTTY);
	ASSERT_ERRNO(ioctl(STDIN_FILENO, TIOCNOTTY), ENOTTY);

	ASSERT_ERRNO(ioctl(master, TIOCGSID, &arg), ENOTTY);
	ASSERT_ERRNO(ioctl(slave, TIOCGSID, &arg), ENOTTY);
	ASSERT_ERRNO(ioctl(STDIN_FILENO, TIOCGSID, &arg), ENOTTY);

	// Operate on the foreground process group

	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(master, TIOCGPGRP, &arg), arg == 0);
	ASSERT_ERRNO(ioctl(slave, TIOCGPGRP, &arg), ENOTTY);
	ASSERT_ERRNO(ioctl(STDIN_FILENO, TIOCGPGRP, &arg), ENOTTY);

	ASSERT_ERRNO(ioctl(master, TIOCSPGRP, &arg), ENOTTY);
	ASSERT_ERRNO(ioctl(slave, TIOCSPGRP, &arg), ENOTTY);
	ASSERT_ERRNO(ioctl(STDIN_FILENO, TIOCSPGRP, &arg), ENOTTY);
}

FN_TEST(not_our_tty)
{
	run_with_nonleader(BOTH_ROLES, check_unrelated_tty);
}

static void check_nonleader_set_tty(void)
{
	// Only session leaders can use `TIOCSCTTY`, but we're not the leader
	ASSERT_ERRNO(ioctl(master, TIOCSCTTY, 0), EPERM);
	ASSERT_ERRNO(ioctl(slave, TIOCSCTTY, 0), EPERM);
	ASSERT_ERRNO(ioctl(STDIN_FILENO, TIOCSCTTY, 0), EPERM);
}

FN_TEST(nonleader_set_tty)
{
	run_with_nonleader(NONLEADER_ONLY, check_nonleader_set_tty);
}

FN_TEST(leader_set_unset_tty)
{
	pid_t arg;

	// We can use `TIOCSCTTY` on the master PTY
	ASSERT_SUCC(ioctl(master, TIOCSCTTY, 0));
	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(master, TIOCGSID, &arg), arg == sid);
	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(slave, TIOCGSID, &arg), arg == sid);

	// `TIOCSCTTY` on the same TTY will succeed
	ASSERT_SUCC(ioctl(master, TIOCSCTTY, 0));
	ASSERT_SUCC(ioctl(slave, TIOCSCTTY, 0));

	// `TIOCSCTTY` on a different TTY will fail
	ASSERT_ERRNO(ioctl(STDIN_FILENO, TIOCSCTTY, 0), EPERM);

	// `TIOCNOTTY` to clear the associated TTY
	ASSERT_ERRNO(ioctl(master, TIOCNOTTY), ENOTTY);
	ASSERT_SUCC(ioctl(slave, TIOCNOTTY));
	ASSERT_ERRNO(ioctl(master, TIOCGSID, &arg), ENOTTY);
	ASSERT_ERRNO(ioctl(slave, TIOCGSID, &arg), ENOTTY);

	// We can also use `TIOCSCTTY` on the slave PTY
	ASSERT_SUCC(ioctl(slave, TIOCSCTTY, 0));
	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(master, TIOCGSID, &arg), arg == sid);
	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(slave, TIOCGSID, &arg), arg == sid);
}

static void check_foreground(void)
{
	pid_t arg;

	// All processes can use `TIOCGPGRP` on the master PTY
	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(master, TIOCGPGRP, &arg), arg == sid);

	// The slave PTY is our controlling terminal, so `TIOCGPGRP` works
	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(slave, TIOCGPGRP, &arg), arg == sid);
}

// On Linux, a child inherits its controlling terminal at `fork()`.
// Acquire it in each foreground test before creating the child.
FN_TEST(query_foreground)
{
	ASSERT_SUCC(ioctl(slave, TIOCSCTTY, 0));
	run_with_nonleader(BOTH_ROLES, check_foreground);
}

static void set_and_check_foreground(int set_fd, int query_fd, pid_t pgid)
{
	pid_t arg = pgid;
	ASSERT_SUCC(ioctl(set_fd, TIOCSPGRP, &arg));
	arg = 0xdeadbeef;
	ASSERT_RES(ioctl(query_fd, TIOCGPGRP, &arg), arg == pgid);
}

static void switch_foreground(void)
{
	// All processes can use `TIOCSPGRP` on the master PTY.
	set_and_check_foreground(master, slave, child_pid);
	set_and_check_foreground(master, slave, sid);

	// The slave PTY is our controlling terminal, so `TIOCSPGRP` works.
	set_and_check_foreground(slave, master, child_pid);
	set_and_check_foreground(slave, master, sid);
}

FN_TEST(set_foreground)
{
	ASSERT_SUCC(ioctl(slave, TIOCSCTTY, 0));
	run_with_nonleader(BOTH_ROLES, switch_foreground);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(slave));
	ASSERT_SUCC(close(master));
}
