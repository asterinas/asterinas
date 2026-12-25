// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <pthread.h>
#include <signal.h>
#include <unistd.h>
#include <sys/syscall.h>
#include <sys/wait.h>

#include "../../common/test.h"

FN_BEFORE_ALL(setpgrp)
{
	ASSERT_SUCC(setpgrp());
}

FN_TEST(kill_dead_process)
{
	pid_t ppid, cpid;
	int status;

	ppid = ASSERT_SUCC(getpid());
	cpid = ASSERT_SUCC(fork());
	if (cpid == 0) {
		exit(EXIT_SUCCESS);
	}
	usleep(200 * 1000);

	ASSERT_SUCC(kill(ppid, SIGCHLD));
	ASSERT_SUCC(kill(-ppid, SIGCHLD));

	// Killing dead processes will succeed.
	ASSERT_SUCC(kill(cpid, SIGCHLD));
	ASSERT_ERRNO(kill(-cpid, SIGCHLD), ESRCH);

	ASSERT_RES(wait(&status), _ret == cpid && WIFEXITED(status) &&
					  WEXITSTATUS(status) == 0);
}

FN_TEST(kill_dead_group)
{
	pid_t ppid, cpid;
	int status;

	ppid = ASSERT_SUCC(getpid());
	cpid = ASSERT_SUCC(fork());
	if (cpid == 0) {
		ASSERT_SUCC(setpgrp());
		exit(EXIT_SUCCESS);
	}
	usleep(200 * 1000);

	ASSERT_SUCC(kill(ppid, SIGCHLD));
	ASSERT_SUCC(kill(-ppid, SIGCHLD));

	// Killing dead process groups will succeed.
	ASSERT_SUCC(kill(cpid, SIGCHLD));
	ASSERT_SUCC(kill(-cpid, SIGCHLD));

	ASSERT_RES(wait(&status), _ret == cpid && WIFEXITED(status) &&
					  WEXITSTATUS(status) == 0);
}

static void *background_thread(void *data)
{
	sleep(3600);
	return NULL;
}

FN_TEST(kill_dead_thread)
{
	pid_t cpid;
	int status;

	cpid = ASSERT_SUCC(fork());
	if (cpid == 0) {
		die_with_worker();
		pthread_t tid;
		ASSERT(pthread_create(&tid, NULL, background_thread, NULL) ==
		       0);
		syscall(SYS_exit, 0);
	}
	usleep(200 * 1000);

	// Killing dead threads will succeed.
	ASSERT_SUCC(kill(cpid, SIGCHLD));
	ASSERT_SUCC(tgkill(cpid, cpid, SIGCHLD));
	ASSERT_SUCC(syscall(SYS_tkill, cpid, SIGCHLD));

	ASSERT_SUCC(kill(cpid, SIGKILL));
	ASSERT_RES(wait(&status), _ret == cpid && WIFSIGNALED(status) &&
					  WTERMSIG(status) == SIGKILL);
}
