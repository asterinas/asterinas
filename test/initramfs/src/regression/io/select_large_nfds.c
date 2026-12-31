// SPDX-License-Identifier: MPL-2.0

#include <sys/select.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#include "../common/test.h"

FN_TEST(select_large_nfds)
{
	fd_set rfds;
	struct timeval tv = { 0, 0 };
	struct timespec ts = { 0, 0 };

	FD_ZERO(&rfds);
	TEST_SUCC(select(1024, &rfds, NULL, NULL, &tv));
	TEST_SUCC(select(2048, &rfds, NULL, NULL, &tv));
	TEST_SUCC(syscall(SYS_pselect6, 2048, &rfds, NULL, NULL, &ts, NULL));
	TEST_ERRNO(select(-1, &rfds, NULL, NULL, &tv), EINVAL);
	TEST_ERRNO(syscall(SYS_pselect6, -1, &rfds, NULL, NULL, &ts, NULL),
		   EINVAL);
}
END_TEST()
