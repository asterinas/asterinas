// SPDX-License-Identifier: MPL-2.0

#include <sys/time.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(alarm_clears_itimer_interval)
{
	struct itimerval armed = {
		.it_interval = { .tv_sec = 0, .tv_usec = 50000 },
		.it_value = { .tv_sec = 2, .tv_usec = 0 },
	};
	struct itimerval cur;

	TEST_SUCC(setitimer(ITIMER_REAL, &armed, NULL));
	TEST_RES(alarm(5), _ret >= 1);
	TEST_SUCC(getitimer(ITIMER_REAL, &cur));
	TEST_RES(cur.it_interval.tv_sec == 0 && cur.it_interval.tv_usec == 0 &&
				 cur.it_value.tv_sec > 0 ?
			 0 :
			 -1,
		 _ret == 0);

	TEST_SUCC(setitimer(ITIMER_REAL, &armed, NULL));
	TEST_RES(alarm(0), _ret >= 1);
	TEST_SUCC(getitimer(ITIMER_REAL, &cur));
	TEST_RES(cur.it_interval.tv_sec == 0 && cur.it_interval.tv_usec == 0 &&
				 cur.it_value.tv_sec == 0 &&
				 cur.it_value.tv_usec == 0 ?
			 0 :
			 -1,
		 _ret == 0);
}
END_TEST()
