// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <linux/futex.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../common/test.h"

FN_TEST(futex_wake_rejects_clock_realtime)
{
	uint32_t u = 0;

	TEST_ERRNO(syscall(SYS_futex, &u, FUTEX_WAKE | FUTEX_CLOCK_REALTIME, 1,
			   NULL, NULL, 0),
		   ENOSYS);
	TEST_ERRNO(syscall(SYS_futex, &u,
			   FUTEX_WAKE_BITSET | FUTEX_CLOCK_REALTIME, 1, NULL,
			   NULL, 1),
		   ENOSYS);
}
END_TEST()
