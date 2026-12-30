// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/param.h>
#include <sys/sysinfo.h>
#include <time.h>
#include <unistd.h>

#include "../common/test.h"

#define TEST_FILE "/ext2/page_cache_reclaim"
#define READ_SIZE (256 * 1024)
#define MAX_RECLAIM_WAITS 1000

static const char zeros[READ_SIZE];
static pthread_barrier_t ready;
static size_t total_bytes, file_bytes, ballast_bytes, page_size;
static char *ballast;
static int fd, num_workers;

struct worker {
	pthread_t thread;
	int index;
};

static void *read_file(void *arg)
{
	int index = ((struct worker *)arg)->index;
	char *buffer = malloc(READ_SIZE);
	ASSERT(buffer != NULL);
	memset(buffer, 0, READ_SIZE);

	/* Anonymous pages create pressure without filling the reclaim queue. */
	size_t start =
		ballast_bytes / page_size * index / num_workers * page_size;
	size_t end = ballast_bytes / page_size * (index + 1) / num_workers *
		     page_size;
	for (size_t offset = start; offset < end; offset += page_size)
		ballast[offset] = 1;

	int rc = pthread_barrier_wait(&ready);
	ASSERT(rc == 0 || rc == PTHREAD_BARRIER_SERIAL_THREAD);

	for (size_t offset = index * READ_SIZE; offset < file_bytes;
	     offset += num_workers * READ_SIZE) {
		ASSERT_RES(pread(fd, buffer, READ_SIZE, offset),
			   _ret == READ_SIZE &&
				   memcmp(buffer, zeros, READ_SIZE) == 0);

		/*
		 * Pause at the reclaim worker's 10% low watermark. Give
		 * reclaim up to ten seconds to catch up each time.
		 */
		int reclaim_waits = 0;
		struct sysinfo info;
		ASSERT_SUCC(sysinfo(&info));
		while ((size_t)info.freeram * info.mem_unit <
		       total_bytes / 10) {
			if (reclaim_waits == MAX_RECLAIM_WAITS) {
				fprintf(stderr,
					"Timed out waiting for page cache reclaim\n");
				exit(EXIT_FAILURE);
			}
			struct timespec pause = { .tv_nsec = 10000000 };
			ASSERT_SUCC(nanosleep(&pause, NULL));
			reclaim_waits++;
			ASSERT_SUCC(sysinfo(&info));
		}
	}

	free(buffer);
	return NULL;
}

/*
 * Sparse ext2 holes create clean cache pages without data-block I/O.
 * Keep the inode and anonymous pages alive until all reads finish:
 * completing the reads then requires reclaiming earlier cache pages.
 */
FN_TEST(read_file_under_memory_pressure)
{
	struct sysinfo info;
	ASSERT_SUCC(sysinfo(&info));
	total_bytes = (size_t)info.totalram * info.mem_unit;
	size_t free_bytes = (size_t)info.freeram * info.mem_unit;
	page_size = ASSERT_RES(sysconf(_SC_PAGESIZE), _ret > 0);

	/* Prefer one reader per CPU to consume CPU-local free memory. */
	cpu_set_t allowed_cpus;
	ASSERT_SUCC(sched_getaffinity(0, sizeof(allowed_cpus), &allowed_cpus));
	size_t cpu_count = CPU_COUNT(&allowed_cpus);

	/*
	 * Reserve 1 MiB per reader for thread overhead.
	 * Limit readers to half of free RAM. They check memory pressure only
	 * after the first read, so that batch must fit in half the cache budget.
	 */
	const size_t worker_bytes = 1024 * 1024 + READ_SIZE;
	size_t cache_bytes = total_bytes / 8;
	size_t worker_budget = MIN(cache_bytes, free_bytes / 2);
	num_workers = MIN(cpu_count, worker_budget / worker_bytes);
	SKIP_TEST_IF(num_workers == 0);

	/* Leave an eighth of RAM for file cache, then read a fifth of RAM. */
	size_t reserve = cache_bytes + num_workers * worker_bytes;
	ballast_bytes = free_bytes > reserve ? free_bytes - reserve : 0;
	ballast_bytes = ballast_bytes / page_size * page_size;

	fd = ASSERT_SUCC(open(TEST_FILE, O_CREAT | O_EXCL | O_RDWR, 0600));
	ASSERT_SUCC(unlink(TEST_FILE));
	file_bytes = (total_bytes / 5 / READ_SIZE + 1) * READ_SIZE;
	ASSERT_SUCC(ftruncate(fd, file_bytes));

	if (ballast_bytes != 0) {
		ballast = mmap(NULL, ballast_bytes, PROT_READ | PROT_WRITE,
			       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
		ASSERT(ballast != MAP_FAILED);
	}

	struct worker *workers = calloc(num_workers, sizeof(*workers));
	ASSERT(workers != NULL);
	ASSERT(pthread_barrier_init(&ready, NULL, num_workers) == 0);

	int index = 0;
	for (int cpu = 0; cpu < CPU_SETSIZE && index < num_workers; cpu++) {
		if (!CPU_ISSET(cpu, &allowed_cpus))
			continue;

		cpu_set_t affinity;
		CPU_ZERO(&affinity);
		CPU_SET(cpu, &affinity);

		/* Request one CPU per reader on kernels that inherit affinity. */
		ASSERT_SUCC(sched_setaffinity(0, sizeof(affinity), &affinity));
		workers[index].index = index;
		ASSERT(pthread_create(&workers[index].thread, NULL, read_file,
				      &workers[index]) == 0);
		index++;
	}
	ASSERT_SUCC(sched_setaffinity(0, sizeof(allowed_cpus), &allowed_cpus));

	for (int i = 0; i < num_workers; i++)
		ASSERT(pthread_join(workers[i].thread, NULL) == 0);

	if (ballast_bytes != 0)
		ASSERT_SUCC(munmap(ballast, ballast_bytes));
	ASSERT_SUCC(close(fd));
	ASSERT(pthread_barrier_destroy(&ready) == 0);
	free(workers);
}
