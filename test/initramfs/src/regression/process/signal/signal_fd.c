// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <signal.h>
#include <sys/signalfd.h>
#include <sys/wait.h>
#include <linux/wait.h>
#include <poll.h>
#include <pthread.h>
#include "../../common/test.h"

int sfd;
sigset_t mask;

FN_BEFORE_ALL(install_signalfd)
{
	sigemptyset(&mask);
	sigaddset(&mask, SIGUSR1);
	sigaddset(&mask, SIGUSR2);
	ASSERT_SUCC(sigprocmask(SIG_BLOCK, &mask, NULL));
	sfd = ASSERT_SUCC(signalfd(-1, &mask, SFD_CLOEXEC | SFD_NONBLOCK));
}

FN_TEST(receive_ignored_signal)
{
	ASSERT(signal(SIGUSR1, SIG_IGN) != SIG_ERR);
	ASSERT(signal(SIGUSR2, SIG_IGN) != SIG_ERR);

	ASSERT_SUCC(raise(SIGUSR1));
	ASSERT_SUCC(raise(SIGUSR2));

	struct signalfd_siginfo fdsi;
	ASSERT_RES(read(sfd, &fdsi, sizeof(fdsi)),
		   _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1);
	ASSERT_RES(read(sfd, &fdsi, sizeof(fdsi)),
		   _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR2);
}

void signal_handler(int signum, siginfo_t *info, void *ucontext)
{
}

FN_TEST(ignored_signal_does_not_interrupt)
{
	int pipefds[2];
	ASSERT_SUCC(pipe(pipefds));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT(signal(SIGUSR1, SIG_IGN) != SIG_ERR);
		struct sigaction sa;
		sa.sa_sigaction = signal_handler;
		sa.sa_flags = SA_SIGINFO;
		ASSERT_SUCC(sigaction(SIGUSR2, &sa, NULL));
		ASSERT_SUCC(sigprocmask(SIG_UNBLOCK, &mask, NULL));

		ASSERT_SUCC(close(pipefds[1]));
		char buf[1];
		ASSERT_ERRNO(read(pipefds[0], buf, sizeof(buf)), EINTR);
		ASSERT_RES(read(pipefds[0], buf, sizeof(buf)), buf[0] == 'a');
		exit(101);
	};

	ASSERT_SUCC(close(pipefds[0]));
	sleep(1);
	ASSERT_SUCC(kill(pid, SIGUSR2));
	sleep(1);
	ASSERT_SUCC(kill(pid, SIGUSR1));
	sleep(1);
	char buf[1] = { 'a' };
	ASSERT_SUCC(write(pipefds[1], buf, sizeof(buf)));

	int status = 0;
	ASSERT_RES(wait4(pid, &status, 0, NULL),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 101);

	ASSERT_SUCC(close(pipefds[1]));
}

FN_TEST(poll_sigchld)
{
	sigset_t mask2;
	sigemptyset(&mask2);
	sigaddset(&mask2, SIGCHLD);

	ASSERT_SUCC(sigprocmask(SIG_BLOCK, &mask2, NULL));

	int sfd2 = ASSERT_SUCC(signalfd(-1, &mask2, SFD_NONBLOCK));

	pid_t pid = ASSERT_SUCC(fork());

	if (pid == 0) {
		exit(101);
	}

	struct pollfd pfd = {
		.fd = sfd2,
		.events = POLLIN,
	};

	ASSERT_RES(poll(&pfd, 1, -1), pfd.revents == POLLIN);
	struct signalfd_siginfo fdsi;
	ASSERT_RES(read(sfd2, &fdsi, sizeof(fdsi)),
		   _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGCHLD);

	int status = 0;
	ASSERT_RES(wait4(pid, &status, 0, NULL),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 101);

	ASSERT_SUCC(close(sfd2));
}

FN_TEST(close_and_reopen_sfd)
{
	struct pollfd pfd = {
		.fd = sfd,
		.events = POLLIN,
	};

	ASSERT_SUCC(raise(SIGUSR1));
	ASSERT_RES(poll(&pfd, 1, -1), pfd.revents == POLLIN);

	ASSERT_SUCC(close(sfd));
	sfd = ASSERT_SUCC(signalfd(-1, &mask, SFD_CLOEXEC | SFD_NONBLOCK));
	pfd.fd = sfd;
	pfd.revents = 0;
	ASSERT_RES(poll(&pfd, 1, -1), pfd.revents == POLLIN);
	struct signalfd_siginfo fdsi;
	ASSERT_RES(read(sfd, &fdsi, sizeof(fdsi)),
		   _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1);
}

FN_TEST(kill_thread)
{
	pid_t pid = ASSERT_SUCC(getpid());
	ASSERT_SUCC(tgkill(pid, pid, SIGUSR1));

	struct signalfd_siginfo fdsi;
	ASSERT_RES(read(sfd, &fdsi, sizeof(fdsi)),
		   _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1);
}

FN_TEST(kill_thread_and_process)
{
	pid_t pid = ASSERT_SUCC(getpid());

	ASSERT_SUCC(tgkill(pid, pid, SIGUSR1));
	ASSERT_SUCC(kill(pid, SIGUSR1));

	struct signalfd_siginfo fdsi[2];
	ASSERT_RES(read(sfd, fdsi, 2 * sizeof(struct signalfd_siginfo)),
		   _ret == 2 * sizeof(struct signalfd_siginfo) &&
			   fdsi[0].ssi_signo == SIGUSR1 &&
			   fdsi[1].ssi_signo == SIGUSR1);
}

FN_TEST(kill_process_and_thread)
{
	pid_t pid = ASSERT_SUCC(getpid());

	ASSERT_SUCC(kill(pid, SIGUSR1));
	ASSERT_SUCC(tgkill(pid, pid, SIGUSR1));

	struct signalfd_siginfo fdsi[2];
	ASSERT_RES(read(sfd, fdsi, 2 * sizeof(struct signalfd_siginfo)),
		   _ret == 2 * sizeof(struct signalfd_siginfo) &&
			   fdsi[0].ssi_signo == SIGUSR1 &&
			   fdsi[1].ssi_signo == SIGUSR1);
}

void *thread_func(void *arg)
{
	ASSERT_SUCC(close(sfd));
	sfd = ASSERT_SUCC(signalfd(-1, &mask, SFD_CLOEXEC));
	sleep(2);
	pid_t pid = ASSERT_SUCC(getpid());
	ASSERT_SUCC(tgkill(pid, pid, SIGUSR1));

	return NULL;
}

FN_TEST(tgkill_other_thread)
{
	pthread_t tid;
	ASSERT(pthread_create(&tid, NULL, thread_func, NULL) == 0);
	sleep(1);
	struct signalfd_siginfo fdsi;
	ASSERT_RES(read(sfd, &fdsi, sizeof(fdsi)),
		   _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1);
	ASSERT(pthread_join(tid, NULL) == 0);
}

void *thread_func2(void *arg)
{
	int *pipefd = (int *)arg;
	pid_t tid = ASSERT_SUCC(gettid());
	ASSERT_SUCC(write(pipefd[1], &tid, sizeof(tid)));
	sleep(1);

	char buf[1];
	ASSERT_RES(read(pipefd[0], buf, sizeof(buf)),
		   _ret == 1 && buf[0] == 'a');

	sigset_t sigset;
	ASSERT_RES(sigprocmask(SIG_BLOCK, NULL, &sigset),
		   sigisemptyset(&sigset));
	ASSERT_RES(sigpending(&sigset), sigisemptyset(&sigset));

	return NULL;
}

FN_TEST(blocking_syscall_dequeue_ignored_signals)
{
	int pipefds[2];
	ASSERT_SUCC(pipe(pipefds));

	sigset_t mask2;
	sigemptyset(&mask2);
	ASSERT_SUCC(sigprocmask(SIG_SETMASK, &mask2, NULL));

	pthread_t tid;
	ASSERT(pthread_create(&tid, NULL, thread_func2, (void *)pipefds) == 0);

	ASSERT(signal(SIGUSR2, SIG_IGN) != SIG_ERR);

	sigaddset(&mask2, SIGUSR2);
	ASSERT_SUCC(sigprocmask(SIG_SETMASK, &mask2, NULL));

	pid_t real_tid;
	ASSERT_SUCC(read(pipefds[0], &real_tid, sizeof(real_tid)));

	sleep(2);
	ASSERT_SUCC(tgkill(getpid(), real_tid, SIGUSR2));
	ASSERT_SUCC(kill(getpid(), SIGUSR2));
	sleep(1);

	sigset_t sigset;
	ASSERT_RES(sigpending(&sigset), sigisemptyset(&sigset));

	char buf[1] = { 'a' };
	ASSERT_RES(write(pipefds[1], buf, sizeof(buf)), _ret == 1);
	ASSERT(pthread_join(tid, NULL) == 0);

	ASSERT_SUCC(close(pipefds[0]));
	ASSERT_SUCC(close(pipefds[1]));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sfd));
}
