// SPDX-License-Identifier: MPL-2.0

#include "../../common/test.h"
#include <signal.h>
#include <unistd.h>
#include <sys/poll.h>

static void on_sigalrm(int sig)
{
	// Do nothing.
}

FN_BEFORE_ALL(set_sigalrm)
{
	ASSERT_SUCC(signal(SIGALRM, &on_sigalrm));
}

FN_TEST(poll_nval)
{
	int fildes[2];
	int rfd, wfd;
	struct pollfd fds[3];

	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];
	ASSERT_SUCC(write(wfd, "", 1));

	fds[0].fd = rfd;
	fds[1].fd = 1000;
	fds[2].fd = wfd;

	fds[0].events = POLLIN | POLLOUT;
	fds[1].events = POLLIN | POLLOUT;
	fds[2].events = POLLIN | POLLOUT;

	ASSERT_RES(poll(fds, 3, 0), _ret == 3 && fds[0].revents == POLLIN &&
					    fds[1].revents == POLLNVAL &&
					    fds[2].revents == POLLOUT);

	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
}

FN_TEST(select_bafd)
{
	fd_set rfds;

	FD_ZERO(&rfds);
	FD_SET(100, &rfds);

	// FIXME: Linux will "ignore any file descriptor in these sets that
	// is greater than the maximum file descriptor number that the
	// process currently has open." See the BUGS section in
	// <https://man7.org/linux/man-pages/man2/select.2.html>.
	// But Asterinas will always report `EBADF` in this case.
#ifdef __asterinas__
	ASSERT_ERRNO(select(200, &rfds, NULL, NULL, NULL), EBADF);
#endif
}

FN_TEST(poll_eintr)
{
	int fildes[2];
	int rfd, wfd;
	struct pollfd fds[2];

	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];

	fds[0].fd = rfd;
	fds[0].events = POLLIN;
	fds[0].revents = POLLIN;

	// A negative FD indicates an invalid entry which the kernel should ignore.
	fds[1].fd = -rfd;
	fds[1].events = POLLIN;
	fds[1].revents = POLLIN;

	// Do a `poll` syscall that will be interrupted by SIGALRM.
	ASSERT_SUCC(alarm(1));
	ASSERT_ERRNO(poll(fds, 2, 2000), EINTR);

	// Even if `poll` fails with `EINTR`, `revents` must be cleared.
	ASSERT_RES(fds[0].revents, _ret == 0);
	ASSERT_RES(fds[1].revents, _ret == 0);
	// However, the FD should not be altered for either valid or invalid entries.
	ASSERT_RES(fds[0].fd, _ret == rfd);
	ASSERT_RES(fds[1].fd, _ret == -rfd);

	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
}

FN_TEST(select_eintr)
{
	int fildes[2];
	int rfd, wfd;
	fd_set rfds;

	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];

	FD_ZERO(&rfds);
	FD_SET(rfd, &rfds);

	// Do a `select` syscall that will be interrupted by SIGALRM.
	ASSERT_SUCC(alarm(1));
	ASSERT_ERRNO(select(rfd + 1, &rfds, NULL, NULL, NULL), EINTR);

	// If `select` fails with `EINTR`, `rfds` will not be cleared.
	ASSERT_RES(FD_ISSET(rfd, &rfds), _ret);

	ASSERT_SUCC(close(rfd));
	ASSERT_SUCC(close(wfd));
}
