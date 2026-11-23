// SPDX-License-Identifier: MPL-2.0

#include <linux/perf_event.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

static int alternate_events(void)
{
	struct perf_event_attr attr = {
		.type = PERF_TYPE_HARDWARE,
		.size = sizeof(attr),
		.exclude_kernel = 1,
	};

	// The next event needs the previous event's counter on a one-counter PMU.
	for (int i = 0; i < 500; i++) {
		attr.config = i % 2 ? PERF_COUNT_HW_CPU_CYCLES :
				      PERF_COUNT_HW_INSTRUCTIONS;
		int fd = syscall(SYS_perf_event_open, &attr, 0, -1, -1, 0UL);
		if (fd < 0 || close(fd) < 0)
			return -1;
	}
	return 0;
}

FN_TEST(last_close_releases_counter_for_next_event)
{
	TEST_RES(alternate_events(), _ret == 0);
}
END_TEST()
