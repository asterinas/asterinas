// SPDX-License-Identifier: MPL-2.0

#include "../common/test.h"

#include <stdlib.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#include <signal.h>
#include <linux/wait.h>
#include <pthread.h>
#include <sys/mman.h>
#include <fcntl.h>

static pid_t pid;
static int status;
static bool stop_observed;

// A child stopped before arming its parent-death signal could outlive
// the worker. Let the parent send signals only after the child is ready.
static pid_t fork_waiting_child(int *ready_fd)
{
	int ready[2];
	ASSERT_SUCC(pipe(ready));
	pid_t child = ASSERT_SUCC(fork());
	if (child == 0) {
		die_with_worker();
		ASSERT_SUCC(close(ready[0]));
		*ready_fd = ready[1];
		return 0;
	}

	ASSERT_SUCC(close(ready[1]));
	char byte;
	ASSERT_RES(read(ready[0], &byte, 1), _ret == 1);
	ASSERT_SUCC(close(ready[0]));
	return child;
}

static void signal_ready(int fd)
{
	ASSERT_RES(write(fd, "R", 1), _ret == 1);
	ASSERT_SUCC(close(fd));
}

FN_BEFORE_ALL(fork_child)
{
	int ready_fd;
	pid = fork_waiting_child(&ready_fd);
	if (pid == 0) {
		signal_ready(ready_fd);
		for (;;)
			pause();
	}
}

FN_TEST(stop_child)
{
	// Stop the child process
	ASSERT_SUCC(kill(pid, SIGSTOP));
	ASSERT_RES(wait4(pid, &status, WSTOPPED, NULL),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
	stop_observed = true;
}

FN_TEST(continue_child)
{
	// A fresh worker has a running child, so SIGCONT would produce no event.
	SKIP_TEST_IF(!stop_observed);

	ASSERT_SUCC(kill(pid, SIGCONT));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED, NULL),
		   _ret == pid && WIFCONTINUED(status));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
}

FN_TEST(wait_nowait)
{
	ASSERT_SUCC(kill(pid, SIGSTOP));

	status = 0;
	ASSERT_ERRNO(wait4(pid, &status, WSTOPPED | WNOWAIT, NULL), EINVAL);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED, NULL),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WNOHANG, NULL),
		   _ret == 0 && status == 0);

	ASSERT_SUCC(kill(pid, SIGCONT));

	status = 0;
	ASSERT_ERRNO(wait4(pid, &status, WCONTINUED | WNOWAIT, NULL), EINVAL);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED, NULL),
		   _ret == pid && WIFCONTINUED(status));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
}

FN_TEST(wait_stopped_and_continued)
{
	ASSERT_SUCC(kill(pid, SIGSTOP));
	sleep(1);
	ASSERT_SUCC(kill(pid, SIGCONT));
	sleep(1);

	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WCONTINUED, NULL),
		   _ret == pid && WIFCONTINUED(status));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WCONTINUED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
}

FN_TEST(continue_not_stopped)
{
	ASSERT_SUCC(kill(pid, SIGCONT));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
}

FN_TEST(stop_continue_continue)
{
	ASSERT_SUCC(kill(pid, SIGSTOP));
	sleep(1);
	ASSERT_SUCC(kill(pid, SIGCONT));
	sleep(1);
	ASSERT_SUCC(kill(pid, SIGCONT));
	sleep(1);

	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WNOHANG, NULL),
		   status == 0 && _ret == 0);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WCONTINUED, NULL),
		   _ret == pid && WIFCONTINUED(status));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WCONTINUED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
}

FN_TEST(stop_continue_stop)
{
	ASSERT_SUCC(kill(pid, SIGSTOP));
	sleep(1);
	ASSERT_SUCC(kill(pid, SIGCONT));
	sleep(1);
	ASSERT_SUCC(kill(pid, SIGSTOP));
	sleep(1);

	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED | WNOHANG, NULL),
		   status == 0);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED, NULL),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WNOHANG, NULL),
		   _ret == 0 && status == 0);

	// Restore the state
	ASSERT_SUCC(kill(pid, SIGCONT));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED, NULL),
		   _ret == pid && WIFCONTINUED(status));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WCONTINUED | WSTOPPED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
}

FN_TEST(stop_stopped)
{
	ASSERT_SUCC(kill(pid, SIGSTOP));
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED, NULL),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);

	ASSERT_SUCC(kill(pid, SIGSTOP));
	sleep(1);
	status = 0;
	ASSERT_RES(wait4(pid, &status, WSTOPPED | WNOHANG, NULL),
		   _ret == 0 && status == 0);
}

static void *wait_for_signal(void *arg)
{
	(void)arg;
	pause();
	return NULL;
}

static void child_process(int ready_fd)
{
	pthread_t t1, t2;

	ASSERT(pthread_create(&t1, NULL, wait_for_signal, NULL) == 0);
	ASSERT(pthread_create(&t2, NULL, wait_for_signal, NULL) == 0);

	signal_ready(ready_fd);
	pthread_join(t1, NULL);
	pthread_join(t2, NULL);

	exit(EXIT_SUCCESS);
}

FN_TEST(multithread)
{
	int ready_fd;
	pid_t child_pid = fork_waiting_child(&ready_fd);
	if (child_pid == 0)
		child_process(ready_fd);

	ASSERT_SUCC(kill(child_pid, SIGSTOP));
	int status = 0;
	ASSERT_RES(wait4(child_pid, &status, WSTOPPED, NULL),
		   _ret == child_pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	ASSERT_RES(wait4(child_pid, &status, WSTOPPED | WNOHANG, NULL),
		   _ret == 0);

	ASSERT_SUCC(kill(child_pid, SIGKILL));
	ASSERT_RES(wait4(child_pid, NULL, 0, NULL), _ret == child_pid);
}

volatile int sigint_counter = 0;
volatile int sigtrap_counter = 0;

void handle_sigint(int signum, siginfo_t *_info, void *_context)
{
	sigint_counter += 1;
}

void handle_sigtrap(int signum, siginfo_t *_info, void *_context)
{
	sigtrap_counter += 1;
}

static void child_process2(int *pipe_fds, int ready_fd)
{
	ASSERT_SUCC(close(pipe_fds[0]));

	struct sigaction new_action = {};
	new_action.sa_sigaction = handle_sigint;
	ASSERT_SUCC(sigaction(SIGINT, &new_action, NULL));

	new_action.sa_sigaction = handle_sigtrap;
	ASSERT_SUCC(sigaction(SIGTRAP, &new_action, NULL));
	signal_ready(ready_fd);

	while (1) {
		usleep(100);
		if (sigint_counter == 1) {
			sigint_counter = 0;
			ASSERT_SUCC(write(pipe_fds[1], "a", 1));
		}
		if (sigtrap_counter == 1) {
			sigtrap_counter = 0;
			ASSERT_SUCC(write(pipe_fds[1], "b", 1));
		}
	}

	exit(EXIT_SUCCESS);
}

FN_TEST(nested_signals)
{
	int pipe_fds[2];
	ASSERT_SUCC(pipe(pipe_fds));

	for (int i = 0; i < 2; i++) {
		int fd = pipe_fds[i];
		int flags = ASSERT_SUCC(fcntl(fd, F_GETFL, 0));
		ASSERT_SUCC(fcntl(fd, F_SETFL, flags | O_NONBLOCK));
	}

	int ready_fd;
	int child_pid = fork_waiting_child(&ready_fd);
	if (child_pid == 0)
		child_process2(pipe_fds, ready_fd);

	ASSERT_SUCC(close(pipe_fds[1]));

	char buf[1] = { 0 };

	// SIGINT -> SIGTRAP
	ASSERT_SUCC(kill(child_pid, SIGINT));
	sleep(1);
	ASSERT_RES(read(pipe_fds[0], buf, 1), _ret == 1 && buf[0] == 'a');

	ASSERT_SUCC(kill(child_pid, SIGTRAP));
	sleep(1);
	ASSERT_RES(read(pipe_fds[0], buf, 1), _ret == 1 && buf[0] == 'b');

	// SIGSTOP -> SIGINT -> SIGTRAP -> SIGCONT
	ASSERT_SUCC(kill(child_pid, SIGSTOP));
	sleep(1);

	// FIXME: The following two read pipe checks are commented out because
	// Asterinas currently handles signals with user-provided handlers
	// when the thread is stopped, while Linux does not.
	ASSERT_SUCC(kill(child_pid, SIGINT));
	sleep(1);
#ifndef __asterinas__
	ASSERT_ERRNO(read(pipe_fds[0], buf, 1), EAGAIN);
#endif

	ASSERT_SUCC(kill(child_pid, SIGTRAP));
	sleep(1);
#ifndef __asterinas__
	ASSERT_ERRNO(read(pipe_fds[0], buf, 1), EAGAIN);
#endif

	ASSERT_RES(wait4(child_pid, &status, WSTOPPED, NULL),
		   _ret == child_pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);

	ASSERT_SUCC(kill(child_pid, SIGCONT));
	sleep(1);
	ASSERT_RES(read(pipe_fds[0], buf, 1), _ret == 1 && buf[0] == 'a');
	ASSERT_RES(read(pipe_fds[0], buf, 1), _ret == 1 && buf[0] == 'b');

	ASSERT_RES(wait4(child_pid, &status, WCONTINUED, NULL),
		   _ret == child_pid && WIFCONTINUED(status));

	// SIGKILL
	ASSERT_SUCC(kill(child_pid, SIGKILL));
	ASSERT_RES(wait4(child_pid, NULL, 0, NULL), _ret == child_pid);
}

FN_AFTER_ALL(kill_stopped)
{
	ASSERT_SUCC(kill(pid, SIGKILL));
	ASSERT_RES(wait4(pid, &status, WSTOPPED, NULL),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
}
