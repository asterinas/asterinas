// SPDX-License-Identifier: MPL-2.0

#include <sys/time.h>

#include "../common/test.h"

FN_TEST(setitimer_null_new)
{
	struct itimerval nv = { .it_interval = { 1, 0 },
				.it_value = { 10, 0 } };
	struct itimerval old = { 0 };
	struct itimerval zero = { 0 };

	TEST_SUCC(setitimer(ITIMER_REAL, &nv, NULL));
	TEST_RES(setitimer(ITIMER_REAL, NULL, &old),
		 old.it_interval.tv_sec == 1 && old.it_value.tv_sec > 0 &&
			 old.it_value.tv_sec <= 10);
	TEST_SUCC(setitimer(ITIMER_REAL, NULL, NULL));
	TEST(setitimer(-1, NULL, &old), EINVAL, _ret == -1);
	TEST_SUCC(setitimer(ITIMER_REAL, &zero, NULL));
	TEST_RES(setitimer(ITIMER_REAL, NULL, &old),
		 old.it_interval.tv_sec == 0 && old.it_value.tv_sec == 0);
}
END_TEST()
