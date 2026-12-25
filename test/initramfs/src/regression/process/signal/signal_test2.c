// SPDX-License-Identifier: MPL-2.0

#include "../../common/test.h"

#include <unistd.h>
#include <signal.h>

static volatile int received_signals;

static void signal_handler(int signum)
{
	++received_signals;
}

static sigset_t sigs;

FN_BEFORE_ALL(sigs)
{
	ASSERT_SUCC(sigemptyset(&sigs));
	ASSERT_SUCC(sigaddset(&sigs, SIGCHLD));
}

FN_TEST(kill_blocked_and_ignored)
{
	signal(SIGCHLD, SIG_DFL);

	received_signals = 0;
	ASSERT_RES(sigprocmask(SIG_BLOCK, &sigs, NULL), received_signals == 0);

	received_signals = 0;
	ASSERT_RES(kill(getpid(), SIGCHLD), received_signals == 0);

	signal(SIGCHLD, &signal_handler);

	received_signals = 0;
	ASSERT_RES(sigprocmask(SIG_UNBLOCK, &sigs, NULL),
		   received_signals == 1);
}

FN_TEST(kill_blocked_not_ignored)
{
	signal(SIGCHLD, SIG_DFL);

	received_signals = 0;
	ASSERT_RES(sigprocmask(SIG_BLOCK, &sigs, NULL), received_signals == 0);

	signal(SIGCHLD, &signal_handler);

	received_signals = 0;
	ASSERT_RES(kill(getpid(), SIGCHLD), received_signals == 0);

	received_signals = 0;
	ASSERT_RES(sigprocmask(SIG_UNBLOCK, &sigs, NULL),
		   received_signals == 1);
}

FN_TEST(change_blocked_to_ignored)
{
	signal(SIGCHLD, &signal_handler);

	received_signals = 0;
	ASSERT_RES(sigprocmask(SIG_BLOCK, &sigs, NULL), received_signals == 0);

	received_signals = 0;
	ASSERT_RES(kill(getpid(), SIGCHLD), received_signals == 0);

	signal(SIGCHLD, SIG_IGN);
	signal(SIGCHLD, &signal_handler);

	received_signals = 0;
	ASSERT_RES(sigprocmask(SIG_UNBLOCK, &sigs, NULL),
		   received_signals == 0);
}
