// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/test.h"

#include <fcntl.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define MAX_ATTEMPTS 128

enum { STARTING, SAMPLING, OBSERVED, STOPPED };

static void *observe_sleep(void *arg)
{
	atomic_int *phase = arg;
	int fd = CHECK(open("/proc/self/stat", O_RDONLY));

	while (atomic_load(phase) == STARTING)
		sched_yield();

	// On SMP the observer can run even if the caller never blocks.
	// Look for the main thread's interruptible sleep in /proc/self/stat.
	while (atomic_load(phase) == SAMPLING) {
		char buf[128];
		ssize_t len = CHECK_WITH(pread(fd, buf, sizeof(buf) - 1, 0),
					 _ret > 0);
		buf[len] = '\0';
		if (strstr(buf, ") S ")) {
			atomic_store(phase, OBSERVED);
			break;
		}
	}

	CHECK(close(fd));
	return NULL;
}

static bool short_sleep_blocks(int syscall_nr)
{
	atomic_int phase = STARTING;
	pthread_t observer;
	CHECK_WITH(pthread_create(&observer, NULL, observe_sleep, &phase),
		   _ret == 0);

	// A 1 ns request used to expire during syscall setup. Repeated calls
	// should let the observer see at least one interruptible sleep.
	const struct timespec req = { .tv_nsec = 1 };
	atomic_store(&phase, SAMPLING);
	for (int i = 0; i < MAX_ATTEMPTS; i++) {
		if (syscall_nr == SYS_nanosleep)
			CHECK(syscall(SYS_nanosleep, &req, NULL));
		else
			CHECK(syscall(SYS_clock_nanosleep, CLOCK_MONOTONIC, 0,
				      &req, NULL));
		if (atomic_load(&phase) == OBSERVED)
			break;
	}

	// Take the result before pthread_join() can put us to sleep.
	bool observed = atomic_exchange(&phase, STOPPED) == OBSERVED;
	CHECK_WITH(pthread_join(observer, NULL), _ret == 0);
	return observed;
}

FN_TEST(short_relative_sleeps)
{
	TEST(short_sleep_blocks(SYS_nanosleep), 0, _ret);
	TEST(short_sleep_blocks(SYS_clock_nanosleep), 0, _ret);
}
END_TEST()
