// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(rt_sigprocmask_how_and_oldset_ordering)
{
	uint64_t old = 0x5555555555555555ULL;
	uint64_t set = 0;

	TEST_SUCC(syscall(SYS_rt_sigprocmask, 99, NULL, &old, 8));

	old = 0x5555555555555555ULL;
	TEST_ERRNO(syscall(SYS_rt_sigprocmask, SIG_BLOCK, (void *)0x1, &old, 8),
		   EFAULT);
	TEST_RES(old == 0x5555555555555555ULL ? 0 : -1, _ret == 0);

	old = 0x5555555555555555ULL;
	TEST_ERRNO(syscall(SYS_rt_sigprocmask, 99, &set, &old, 8), EINVAL);
	TEST_RES(old == 0x5555555555555555ULL ? 0 : -1, _ret == 0);

	set = 1ULL << (SIGUSR1 - 1);
	old = 0;
	TEST_SUCC(syscall(SYS_rt_sigprocmask, SIG_BLOCK, &set, &old, 8));
	uint64_t after = 0;
	TEST_SUCC(syscall(SYS_rt_sigprocmask, SIG_UNBLOCK, &set, &after, 8));
	TEST_RES((after & set) == set ? 0 : -1, _ret == 0);
}
END_TEST()
