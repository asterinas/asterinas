// SPDX-License-Identifier: MPL-2.0

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

int main(void)
{
	struct timespec start, end;
	const struct timespec interval = { .tv_sec = 2 };
	const char start_marker[] = "clock probe start\n";

	setvbuf(stdout, NULL, _IONBF, 0);
	if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) {
		perror("clock_gettime");
		return EXIT_FAILURE;
	}
	if (write(STDOUT_FILENO, start_marker, sizeof(start_marker) - 1) !=
	    sizeof(start_marker) - 1) {
		perror("clock probe start");
		return EXIT_FAILURE;
	}
	if (nanosleep(&interval, NULL) != 0 ||
	    clock_gettime(CLOCK_MONOTONIC, &end) != 0) {
		perror("clock probe");
		return EXIT_FAILURE;
	}
	int64_t elapsed = (end.tv_sec - start.tv_sec) * INT64_C(1000000000) +
		end.tv_nsec - start.tv_nsec;
	printf("clock probe elapsed ns %lld\n", (long long)elapsed);

	/* Keep PID 1 alive until the host stops QEMU. */
	for (;;)
		pause();
}
