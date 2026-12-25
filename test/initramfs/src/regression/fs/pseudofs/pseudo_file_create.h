// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <fcntl.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/eventfd.h>
#include <sys/timerfd.h>
#include <sys/signalfd.h>
#include <sys/epoll.h>
#include <sys/inotify.h>
#include <sys/wait.h>
#include <sys/syscall.h>
#include <sys/mman.h>
#include <signal.h>

#include "../../common/test.h"

int pipe_1[2], pipe_2[2];
int sock[2];
int epoll_fd, event_fd, timer_fd, signal_fd, inotify_fd, pid_fd, mem_fd;
int ns_uts_fd;
pid_t child;

FN_BEFORE_ALL(create)
{
	ASSERT_SUCC(pipe(pipe_1));
	ASSERT_SUCC(pipe(pipe_2));
	ASSERT_SUCC(socketpair(AF_UNIX, SOCK_STREAM, 0, sock));

	epoll_fd = ASSERT_SUCC(epoll_create1(EPOLL_CLOEXEC));
	event_fd = ASSERT_SUCC(eventfd(0, EFD_CLOEXEC));
	timer_fd = ASSERT_SUCC(timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC));
	inotify_fd = ASSERT_SUCC(inotify_init1(0));
	mem_fd = ASSERT_SUCC(memfd_create("test_memfd", MFD_CLOEXEC));

	sigset_t mask;
	ASSERT_SUCC(sigemptyset(&mask));
	ASSERT_SUCC(sigaddset(&mask, SIGUSR1));
	signal_fd = ASSERT_SUCC(signalfd(-1, &mask, SFD_CLOEXEC));

	child = ASSERT_SUCC(fork());
	if (child == 0) {
		die_with_worker();
		pause();
		exit(-1);
	}
	pid_fd = ASSERT_SUCC(syscall(SYS_pidfd_open, child, 0));

	ns_uts_fd = ASSERT_SUCC(open("/proc/self/ns/uts", O_RDONLY));
}

static void __attribute__((unused)) fd_path(int fd, char *buf, size_t buflen)
{
	ASSERT_RES(snprintf(buf, buflen, "/proc/self/fd/%d", fd),
		   _ret > 0 && _ret < buflen);
}

static void __attribute__((unused)) fdinfo_path(int fd, char *buf,
						size_t buflen)
{
	ASSERT_RES(snprintf(buf, buflen, "/proc/self/fdinfo/%d", fd),
		   _ret > 0 && _ret < buflen);
}
