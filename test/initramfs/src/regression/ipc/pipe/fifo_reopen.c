// SPDX-License-Identifier: MPL-2.0

#include <fcntl.h>
#include <poll.h>
#include <sys/epoll.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define FIFO_PATH "/tmp/fifo_reopen"

FN_SETUP(create_fifo)
{
	unlink(FIFO_PATH);
	CHECK(mkfifo(FIFO_PATH, 0600));
}
END_SETUP()

FN_TEST(new_writer_clears_hangup)
{
	int epfd, rfd, wfd;
	struct epoll_event ev = { .events = EPOLLIN };
	struct pollfd pfd = { .events = POLLIN };

	rfd = TEST_SUCC(open(FIFO_PATH, O_RDONLY | O_NONBLOCK));
	pfd.fd = rfd;
	epfd = TEST_SUCC(epoll_create1(0));
	TEST_SUCC(epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &ev));

	// The last writer is gone.
	wfd = TEST_SUCC(open(FIFO_PATH, O_WRONLY | O_NONBLOCK));
	TEST_SUCC(close(wfd));
	TEST_RES(poll(&pfd, 1, 0), _ret == 1 && pfd.revents == POLLHUP);
	TEST_RES(epoll_wait(epfd, &ev, 1, 0),
		 _ret == 1 && ev.events == EPOLLHUP);

	// A new writer shows up.
	wfd = TEST_SUCC(open(FIFO_PATH, O_WRONLY | O_NONBLOCK));
	TEST_RES(poll(&pfd, 1, 0), _ret == 0);
	TEST_RES(epoll_wait(epfd, &ev, 1, 0), _ret == 0);

	// The new writer works as usual.
	TEST_RES(write(wfd, "a", 1), _ret == 1);
	TEST_RES(poll(&pfd, 1, 0), _ret == 1 && pfd.revents == POLLIN);
	TEST_RES(epoll_wait(epfd, &ev, 1, 0),
		 _ret == 1 && ev.events == EPOLLIN);

	TEST_SUCC(close(wfd));
	TEST_SUCC(close(epfd));
	TEST_SUCC(close(rfd));
}
END_TEST()

FN_SETUP(remove_fifo)
{
	CHECK(unlink(FIFO_PATH));
}
END_SETUP()
