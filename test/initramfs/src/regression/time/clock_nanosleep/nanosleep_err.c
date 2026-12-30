// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/test.h"

#include <signal.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#define SIGNAL_INTERVAL_US 100000
#define MAX_SIGNALS 100

static volatile sig_atomic_t signal_count;

static void interrupt_sleep(int signum)
{
	(void)signum;
	// Bound the test if the kernel restarts the sleep after every signal.
	if (++signal_count >= MAX_SIGNALS)
		_exit(EXIT_FAILURE);
}

FN_TEST(clock_nanosleep_unknown_flag_bit)
{
	struct timespec req = { .tv_sec = 0, .tv_nsec = 0 };

	// The flag (`0xdeadbeef`) is neither 0 nor `TIMER_ABSTIME`.
	// Linux will ignore unknown flag bits.
	TEST_SUCC(syscall(SYS_clock_nanosleep, CLOCK_MONOTONIC, 0xdeadbeef,
			  &req, NULL));
}
END_TEST()

FN_TEST(clock_nanosleep_remaining_time_on_eintr)
{
	struct sigaction action = {
		.sa_handler = interrupt_sleep,
		.sa_flags = SA_RESTART,
	};
	TEST_SUCC(sigemptyset(&action.sa_mask));
	TEST_SUCC(sigaction(SIGALRM, &action, NULL));

	// Repeat delivery in case the first signal arrives before syscall entry.
	struct itimerval timer = {
		.it_interval.tv_usec = SIGNAL_INTERVAL_US,
		.it_value.tv_usec = SIGNAL_INTERVAL_US,
	};
	TEST_SUCC(setitimer(ITIMER_REAL, &timer, NULL));

	// An interrupted relative sleep must report less than the full request.
	struct timespec req = { .tv_sec = 1 };
	struct timespec rem = {};
	TEST(syscall(SYS_clock_nanosleep, CLOCK_MONOTONIC, 0, &req, &rem),
	     EINTR,
	     _ret == -1 && signal_count > 0 && rem.tv_sec == 0 &&
		     rem.tv_nsec > 0 && rem.tv_nsec < 1000000000);

	// An absolute sleep leaves the remaining-time buffer untouched.
	TEST_SUCC(clock_gettime(CLOCK_MONOTONIC, &req));
	req.tv_sec++;
	rem = (struct timespec){ .tv_sec = -1, .tv_nsec = -1 };
	signal_count = 0;
	TEST(syscall(SYS_clock_nanosleep, CLOCK_MONOTONIC, TIMER_ABSTIME, &req,
		     &rem),
	     EINTR,
	     _ret == -1 && signal_count > 0 && rem.tv_sec == -1 &&
		     rem.tv_nsec == -1);

	struct itimerval stopped_timer = {};
	TEST_SUCC(setitimer(ITIMER_REAL, &stopped_timer, NULL));
}
END_TEST()
