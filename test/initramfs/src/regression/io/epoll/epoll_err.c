// SPDX-License-Identifier: MPL-2.0

#include "../../common/test.h"
#include <signal.h>
#include <sys/epoll.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

FN_TEST(epoll_add_del)
{
	int fildes[2];
	int epfd, rfd, wfd, rfd2;
	struct epoll_event ev;

	// Setup pipes
	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];
	ASSERT_SUCC(write(wfd, "", 1));

	// Setup epoll
	epfd = ASSERT_SUCC(epoll_create1(0));
	ev.events = EPOLLIN;
	ev.data.fd = rfd;
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &ev));

	// Dup and close
	rfd2 = dup(rfd);
	close(rfd);

	// No way to operate on closed file descriptors
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 1 && ev.data.fd == rfd);
	ASSERT_ERRNO(epoll_ctl(epfd, EPOLL_CTL_DEL, rfd, NULL), EBADF);
	ASSERT_ERRNO(epoll_ctl(epfd, EPOLL_CTL_DEL, rfd2, NULL), ENOENT);

	// Old file descriptor and new file
	ASSERT_RES(pipe(fildes), fildes[0] == rfd);
	ASSERT_ERRNO(epoll_ctl(epfd, EPOLL_CTL_DEL, rfd, NULL), ENOENT);
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &ev));
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_DEL, rfd, NULL));
	ASSERT_SUCC(close(fildes[0]));
	ASSERT_SUCC(close(fildes[1]));

	// Old file descriptor and old file
	ASSERT_RES(dup(rfd2), _ret == rfd);
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_DEL, rfd, NULL));

	// Clean up
	ASSERT_SUCC(close(epfd));
	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
	ASSERT_SUCC(close(rfd2));
}

FN_TEST(epoll_mod)
{
	int fildes[2];
	int epfd, rfd, wfd;
	struct epoll_event ev;
	char buf[1];

	// Setup pipes
	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];
	ASSERT_SUCC(write(wfd, "", 1));

	// Setup epoll
	epfd = ASSERT_SUCC(epoll_create1(0));
	ev.events = EPOLLOUT;
	ev.data.fd = rfd;
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &ev));

	// Wait for EPOLLOUT
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);

	// Modify the events
	ev.events = EPOLLIN;
	ev.data.fd = rfd;
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_MOD, rfd, &ev));

	// Wait for EPOLLIN
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 1);
	ASSERT_SUCC(read(rfd, buf, 1));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);
	ASSERT_SUCC(write(wfd, "", 1));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 1);

	// Clean up
	ASSERT_SUCC(close(epfd));
	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
}

FN_TEST(epoll_flags_et)
{
	int fildes[2];
	int epfd, rfd, wfd;
	struct epoll_event ev;

	// Setup pipes
	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];

	// Setup epoll
	epfd = ASSERT_SUCC(epoll_create1(0));
	ev.events = EPOLLIN | EPOLLET;
	ev.data.fd = rfd;
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &ev));

	// Wait for EPOLLIN after writing something
	ASSERT_SUCC(write(wfd, "", 1));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 1);

	// Wait for EPOLLIN without writing something
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);

	// Wait for EPOLLIN after writing something
	ASSERT_SUCC(write(wfd, "", 1));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 1);

	// Clean up
	ASSERT_SUCC(close(epfd));
	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
}

FN_TEST(epoll_flags_oneshot)
{
	int fildes[2];
	int epfd, rfd, wfd;
	struct epoll_event ev;

	// Setup pipes
	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];

	// Setup epoll
	epfd = ASSERT_SUCC(epoll_create1(0));
	ev.events = EPOLLIN | EPOLLONESHOT;
	ev.data.fd = rfd;
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &ev));

	// Wait for EPOLLIN after writing something
	ASSERT_SUCC(write(wfd, "", 1));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 1);

	// Wait for EPOLLIN without writing something
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);

	// Wait for EPOLLIN after writing something
	ASSERT_SUCC(write(wfd, "", 1));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);

	// Wait for EPOLLIN after rearming epoll
	ev.events = EPOLLIN | EPOLLONESHOT;
	ev.data.fd = rfd;
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_MOD, rfd, &ev));
	ASSERT_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 1);

	// Clean up
	ASSERT_SUCC(close(epfd));
	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
}

FN_TEST(epoll_pwait2_sigsetsize_invalid)
{
	int fildes[2];
	int epfd, rfd, wfd;
	struct epoll_event ev;
	struct timespec ts = { 0, 0 };
	sigset_t mask;

	// Setup pipes
	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];

	// Setup epoll
	epfd = ASSERT_SUCC(epoll_create1(0));
	ev.events = EPOLLIN;
	ev.data.fd = rfd;
	ASSERT_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &ev));

	// Write something to the pipe
	ASSERT_SUCC(write(wfd, "x", 1));

	// If `sigmask` is specified, `sigsetsize` must be 8
	sigemptyset(&mask);
	ASSERT_ERRNO(syscall(SYS_epoll_pwait2, epfd, &ev, 1, &ts, &mask, 0),
		     EINVAL);
	ASSERT_ERRNO(syscall(SYS_epoll_pwait2, epfd, &ev, 1, &ts, &mask, 4),
		     EINVAL);
	ASSERT_RES(syscall(SYS_epoll_pwait2, epfd, &ev, 1, &ts, &mask, 8),
		   _ret == 1);
	ASSERT_ERRNO(syscall(SYS_epoll_pwait2, epfd, &ev, 1, &ts, &mask, 16),
		     EINVAL);

	// Otherwise, `sigsetsize` will be ignored
	ASSERT_RES(syscall(SYS_epoll_pwait2, epfd, &ev, 1, &ts, NULL, 0),
		   _ret == 1);
	ASSERT_RES(syscall(SYS_epoll_pwait2, epfd, &ev, 1, &ts, NULL, 99),
		   _ret == 1);

	// Clean up
	ASSERT_SUCC(close(epfd));
	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
}
