// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sched.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(sched_param)
{
	struct sched_param param;

	ASSERT_ERRNO(sched_getscheduler(-100), EINVAL);
	ASSERT_ERRNO(sched_getscheduler(1234567890), ESRCH);
	ASSERT_RES(sched_getscheduler(0), _ret == SCHED_OTHER);

	ASSERT_ERRNO(sched_getparam(0, NULL), EINVAL);
	ASSERT_ERRNO(sched_getparam(0, (void *)1), EFAULT);
	ASSERT_RES(sched_getparam(0, &param),
		   _ret == 0 && param.sched_priority == 0);

	param.sched_priority = 50;
	ASSERT_ERRNO(sched_setscheduler(0, SCHED_FIFO, NULL), EINVAL);
	ASSERT_ERRNO(sched_setscheduler(0, SCHED_FIFO, (void *)1), EFAULT);
	ASSERT_ERRNO(sched_setscheduler(0, 1234567890, &param), EINVAL);
	ASSERT_ERRNO(sched_setscheduler(-100, SCHED_FIFO, &param), EINVAL);
	ASSERT_ERRNO(sched_setscheduler(1234567890, SCHED_FIFO, &param), ESRCH);
	ASSERT_RES(sched_setscheduler(0, SCHED_FIFO, &param), _ret == 0);
	usleep(200 * 1000);

	ASSERT_RES(sched_getscheduler(0), _ret == SCHED_FIFO);
	ASSERT_RES(sched_getparam(0, &param),
		   _ret == 0 && param.sched_priority == 50);

	param.sched_priority = 1234567890;
	ASSERT_ERRNO(sched_setparam(0, NULL), EINVAL);
	ASSERT_ERRNO(sched_setparam(0, (void *)1), EFAULT);
	ASSERT_ERRNO(sched_setparam(-100, &param), EINVAL);
	ASSERT_ERRNO(sched_setparam(1234567890, &param), ESRCH);
	ASSERT_ERRNO(sched_setparam(0, &param), EINVAL);
	param.sched_priority = 51;
	ASSERT_RES(sched_setparam(0, &param), _ret == 0);
	usleep(200 * 1000);

	ASSERT_RES(sched_getparam(0, &param),
		   _ret == 0 && param.sched_priority == 51);
}

FN_TEST(sched_prio_limit)
{
	ASSERT_ERRNO(sched_get_priority_max(-100), EINVAL);
	ASSERT_ERRNO(sched_get_priority_max(1234567890), EINVAL);
	ASSERT_ERRNO(sched_get_priority_min(-100), EINVAL);
	ASSERT_ERRNO(sched_get_priority_min(1234567890), EINVAL);

	ASSERT_RES(sched_get_priority_max(SCHED_OTHER), _ret == 0);
	ASSERT_RES(sched_get_priority_min(SCHED_OTHER), _ret == 0);

	ASSERT_RES(sched_get_priority_max(SCHED_FIFO), _ret == 99);
	ASSERT_RES(sched_get_priority_min(SCHED_FIFO), _ret == 1);

	ASSERT_RES(sched_get_priority_max(SCHED_RR), _ret == 99);
	ASSERT_RES(sched_get_priority_min(SCHED_RR), _ret == 1);

#ifdef __USE_GNU
	ASSERT_RES(sched_get_priority_max(SCHED_IDLE), _ret == 0);
	ASSERT_RES(sched_get_priority_min(SCHED_IDLE), _ret == 0);
#endif
}
