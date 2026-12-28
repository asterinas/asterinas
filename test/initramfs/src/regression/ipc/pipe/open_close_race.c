/* SPDX-License-Identifier: MPL-2.0 */

/*
 * Opening a writer while the last writer is being closed must not leave the
 * new writer in a stale shut-down state.
 *
 * `PipeHandle::drop` decrements the writer count and then shuts down the
 * writer endpoint as two separate steps. `Pipe::open_handle` increments the
 * count and then activates the endpoint as two separate steps. If the two
 * interleave, the close can decide to shut down after the open has already
 * activated, so the surviving writer sees EPIPE (and a reader would see a
 * false EOF) even though a reader is still open.
 *
 * While a reader fd is held open, write() on any open writer fd must never
 * fail with EPIPE. Cycling writers through open/write/close on a FIFO drives
 * the handle-count bookkeeping hard enough to expose the race. Requires SMP:
 * on a single CPU the two halves of each path cannot overlap.
 */

#define _GNU_SOURCE

#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define FIFO_PATH "/tmp/aster_pipe_open_close_race"
#define NUM_THREADS 4
#define ROUNDS 200000

static int reader_fd;
static _Atomic long epipe_count;
static _Atomic long open_fail_count;
static _Atomic int next_cpu;

static void pin_to_next_cpu(void)
{
	cpu_set_t set;
	int id = __atomic_fetch_add(&next_cpu, 1, __ATOMIC_RELAXED);

	CPU_ZERO(&set);
	CPU_SET(id % 4, &set);
	sched_setaffinity(0, sizeof(set), &set);
}

static void *cycle_writer(void *arg)
{
	pin_to_next_cpu();

	for (long i = 0; i < ROUNDS; i++) {
		int w = open(FIFO_PATH, O_WRONLY | O_NONBLOCK);
		if (w < 0) {
			/* A reader is held open, so this must never happen. */
			__atomic_fetch_add(&open_fail_count, 1, __ATOMIC_RELAXED);
			continue;
		}

		char c = 'x';
		ssize_t n = write(w, &c, 1);
		if (n < 0 && errno == EPIPE)
			__atomic_fetch_add(&epipe_count, 1, __ATOMIC_RELAXED);

		close(w);
	}

	return NULL;
}

FN_SETUP(setup_fifo)
{
	signal(SIGPIPE, SIG_IGN);
	unlink(FIFO_PATH);
	CHECK(mkfifo(FIFO_PATH, 0600));
	reader_fd = CHECK(open(FIFO_PATH, O_RDONLY | O_NONBLOCK));
}
END_SETUP()

FN_TEST(live_writer_never_gets_epipe)
{
	pthread_t threads[NUM_THREADS];

	for (int i = 0; i < NUM_THREADS; i++)
		TEST_SUCC(pthread_create(&threads[i], NULL, cycle_writer, NULL));

	for (int i = 0; i < NUM_THREADS; i++)
		TEST_SUCC(pthread_join(threads[i], NULL));

	TEST_RES(open_fail_count, _ret == 0);
	TEST_RES(epipe_count, _ret == 0);
}
END_TEST()

FN_SETUP(cleanup_fifo)
{
	CHECK(close(reader_fd));
	CHECK(unlink(FIFO_PATH));
}
END_SETUP()
