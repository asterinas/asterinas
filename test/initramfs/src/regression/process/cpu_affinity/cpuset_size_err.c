// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(sched_getaffinity_rejects_small_cpuset_size)
{
	unsigned long mask = 0;

	TEST_ERRNO(syscall(SYS_sched_getaffinity, 0, 1, &mask), EINVAL);
	TEST_ERRNO(syscall(SYS_sched_getaffinity, 0, sizeof(long) - 1, &mask),
		   EINVAL);
	TEST_SUCC(syscall(SYS_sched_getaffinity, 0, sizeof(mask), &mask));
}
END_TEST()
