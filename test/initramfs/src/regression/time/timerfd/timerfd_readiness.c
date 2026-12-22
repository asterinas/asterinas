// SPDX-License-Identifier: MPL-2.0

#include <stdint.h>
#include <sys/epoll.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>

#include "../../common/test.h"

static int tfd;
static int epfd;
static struct epoll_event ev;

static const struct itimerspec ten_ms = {
	.it_value = { .tv_sec = 0, .tv_nsec = 10 * 1000 * 1000 },
};
static const struct itimerspec disarmed = { 0 };

FN_BEFORE_ALL(create)
{
	tfd = ASSERT_SUCC(timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK));
	epfd = ASSERT_SUCC(epoll_create1(0));

	struct epoll_event add = { .events = EPOLLIN, .data.fd = tfd };
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, tfd, &add));
}

FN_TEST(disarm_clears_readiness)
{
	uint64_t ticks;

	ASSERT_SUCC(timerfd_settime(tfd, 0, &ten_ms, NULL));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 1000), _ret == 1);

	// Disarming resets the expiration count, so the fd is no longer readable.
	ASSERT_SUCC(timerfd_settime(tfd, 0, &disarmed, NULL));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);
	ASSERT_ERRNO(read(tfd, &ticks, sizeof(ticks)), EAGAIN);
}

FN_TEST(read_clears_readiness)
{
	uint64_t ticks;

	ASSERT_SUCC(timerfd_settime(tfd, 0, &ten_ms, NULL));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 1000), _ret == 1);

	ASSERT_RES(read(tfd, &ticks, sizeof(ticks)),
		   _ret == sizeof(ticks) && ticks == 1);
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);
}

FN_TEST(rearm_restores_readiness)
{
	uint64_t ticks;

	ASSERT_SUCC(timerfd_settime(tfd, 0, &ten_ms, NULL));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 1000), _ret == 1);

	// Rearming also resets the count; the fd becomes readable again only
	// when the new timeout expires.
	ASSERT_SUCC(timerfd_settime(tfd, 0, &ten_ms, NULL));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 1000), _ret == 1);
	ASSERT_RES(read(tfd, &ticks, sizeof(ticks)),
		   _ret == sizeof(ticks) && ticks == 1);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(epfd));
	ASSERT_SUCC(close(tfd));
}
