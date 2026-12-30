// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <signal.h>
#include <string.h>
#include <unistd.h>
#include <sys/syscall.h>

#include "../../common/test.h"

static long rt_sigpending(void *set, size_t sigsetsize)
{
	return syscall(SYS_rt_sigpending, set, sigsetsize);
}

sigset_t blocked;

FN_BEFORE_ALL(block_sigusr1)
{
	sigemptyset(&blocked);
	sigaddset(&blocked, SIGUSR1);
	ASSERT_SUCC(sigprocmask(SIG_BLOCK, &blocked, NULL));
	ASSERT_SUCC(raise(SIGUSR1));
}

FN_TEST(sigsetsize_larger_than_eight_rejected)
{
	unsigned char buf[16];

	ASSERT_ERRNO(rt_sigpending(buf, 9), EINVAL);
	ASSERT_ERRNO(rt_sigpending(buf, 16), EINVAL);
}

FN_TEST(sigsetsize_equal_to_eight)
{
	unsigned long val = 0;

	ASSERT_SUCC(rt_sigpending(&val, 8));
	ASSERT_RES(rt_sigpending(&val, 8), val & (1UL << (SIGUSR1 - 1)));
}

FN_TEST(sigsetsize_smaller_than_eight)
{
	unsigned char buf[8];

	// sigsetsize = 4: should write the lower 4 bytes containing SIGUSR1
	memset(buf, 0, sizeof(buf));
	ASSERT_RES(rt_sigpending(buf, 4),
		   buf[((SIGUSR1 - 1) / 8)] & (1U << ((SIGUSR1 - 1) % 8)));

	// sigsetsize = 0: no-op, should succeed
	ASSERT_SUCC(rt_sigpending(buf, 0));
}

FN_TEST(null_pointer_rejected)
{
	ASSERT_ERRNO(rt_sigpending(NULL, 8), EFAULT);
}

FN_AFTER_ALL(cleanup)
{
	signal(SIGUSR1, SIG_IGN);
	ASSERT_SUCC(sigprocmask(SIG_UNBLOCK, &blocked, NULL));
}
