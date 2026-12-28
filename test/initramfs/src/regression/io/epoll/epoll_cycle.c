// SPDX-License-Identifier: MPL-2.0

#include "../../common/test.h"
#include <sys/epoll.h>
#include <unistd.h>

// An epoll file cannot be used as the target of any epoll_ctl command,
// whether it is referred to by the same fd or by a duplicated one.
FN_TEST(epoll_self_disallowed)
{
	struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 0 };
	int epfd, dup_epfd;

	epfd = TEST_SUCC(epoll_create1(0));
	dup_epfd = TEST_SUCC(dup(epfd));

	TEST_ERRNO(epoll_ctl(epfd, EPOLL_CTL_ADD, epfd, &ev), EINVAL);
	TEST_ERRNO(epoll_ctl(epfd, EPOLL_CTL_ADD, dup_epfd, &ev), EINVAL);
	TEST_ERRNO(epoll_ctl(dup_epfd, EPOLL_CTL_ADD, epfd, &ev), EINVAL);

	TEST_ERRNO(epoll_ctl(epfd, EPOLL_CTL_DEL, epfd, NULL), EINVAL);
	TEST_ERRNO(epoll_ctl(epfd, EPOLL_CTL_DEL, dup_epfd, NULL), EINVAL);
	TEST_ERRNO(epoll_ctl(dup_epfd, EPOLL_CTL_DEL, epfd, NULL), EINVAL);

	TEST_ERRNO(epoll_ctl(epfd, EPOLL_CTL_MOD, epfd, &ev), EINVAL);
	TEST_ERRNO(epoll_ctl(epfd, EPOLL_CTL_MOD, dup_epfd, &ev), EINVAL);
	TEST_ERRNO(epoll_ctl(dup_epfd, EPOLL_CTL_MOD, epfd, &ev), EINVAL);

	TEST_SUCC(close(epfd));
	TEST_SUCC(close(dup_epfd));
}
END_TEST()

// An epoll file cannot watch an epoll file that watches it, directly or through
// a chain of epoll files. On Linux the addition fails with `ELOOP`.
FN_TEST(epoll_cycle_disallowed)
{
	struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 0 };
	int a, b, c, dup_a;

	a = TEST_SUCC(epoll_create1(0));
	b = TEST_SUCC(epoll_create1(0));
	c = TEST_SUCC(epoll_create1(0));

	// It is fine for `a` to watch `b`.
	TEST_SUCC(epoll_ctl(a, EPOLL_CTL_ADD, b, &ev));

	// But then `b` must not watch `a`.
	TEST_ERRNO(epoll_ctl(b, EPOLL_CTL_ADD, a, &ev), ELOOP);

	// Longer cycles are rejected as well: `a -> b -> c -> a`.
	TEST_SUCC(epoll_ctl(b, EPOLL_CTL_ADD, c, &ev));
	TEST_ERRNO(epoll_ctl(c, EPOLL_CTL_ADD, a, &ev), ELOOP);

	// The identity of the target is what matters, not the file descriptor.
	dup_a = TEST_SUCC(dup(a));
	TEST_ERRNO(epoll_ctl(c, EPOLL_CTL_ADD, dup_a, &ev), ELOOP);

	TEST_SUCC(close(a));
	TEST_SUCC(close(b));
	TEST_SUCC(close(c));
	TEST_SUCC(close(dup_a));
}
END_TEST()

// A diamond is not a loop: several paths to the same epoll file are fine.
FN_TEST(epoll_diamond_allowed)
{
	struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 0 };
	int a, b, c, d;

	a = TEST_SUCC(epoll_create1(0));
	b = TEST_SUCC(epoll_create1(0));
	c = TEST_SUCC(epoll_create1(0));
	d = TEST_SUCC(epoll_create1(0));

	// a -> b, a -> c, b -> d, c -> d
	TEST_SUCC(epoll_ctl(a, EPOLL_CTL_ADD, b, &ev));
	TEST_SUCC(epoll_ctl(a, EPOLL_CTL_ADD, c, &ev));
	TEST_SUCC(epoll_ctl(b, EPOLL_CTL_ADD, d, &ev));
	TEST_SUCC(epoll_ctl(c, EPOLL_CTL_ADD, d, &ev));

	// But no path may lead back to `a`.
	TEST_ERRNO(epoll_ctl(d, EPOLL_CTL_ADD, a, &ev), ELOOP);

	TEST_SUCC(close(a));
	TEST_SUCC(close(b));
	TEST_SUCC(close(c));
	TEST_SUCC(close(d));
}
END_TEST()

// Nesting must keep working: readiness propagates up a chain of epoll files.
FN_TEST(epoll_nested_ready)
{
	struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 0 };
	int a, b, p[2];

	a = TEST_SUCC(epoll_create1(0));
	b = TEST_SUCC(epoll_create1(0));
	TEST_SUCC(pipe(p));

	// `a` watches `b`, and `b` watches the read end of the pipe.
	TEST_SUCC(epoll_ctl(a, EPOLL_CTL_ADD, b, &ev));
	TEST_SUCC(epoll_ctl(b, EPOLL_CTL_ADD, p[0], &ev));

	// Writing to the pipe must make `a` report `b` as ready.
	TEST_SUCC(write(p[1], "x", 1));
	TEST_RES(epoll_wait(a, &ev, 1, 0), _ret == 1);

	TEST_SUCC(close(a));
	TEST_SUCC(close(b));
	TEST_SUCC(close(p[0]));
	TEST_SUCC(close(p[1]));
}
END_TEST()
