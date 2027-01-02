// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <pthread.h>
#include <signal.h>
#include <unistd.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>

#include "../../common/test.h"
#include "../../common/yama_ptrace_scope.h"

FN_SETUP(setpgrp)
{
	CHECK(setpgrp());
}
END_SETUP()

FN_TEST(kill_dead_process)
{
	pid_t ppid, cpid;
	int status;

	ppid = TEST_SUCC(getpid());
	cpid = TEST_SUCC(fork());
	if (cpid == 0) {
		exit(EXIT_SUCCESS);
	}
	usleep(200 * 1000);

	TEST_SUCC(kill(ppid, SIGCHLD));
	TEST_SUCC(kill(-ppid, SIGCHLD));

	// Killing dead processes will succeed.
	TEST_SUCC(kill(cpid, SIGCHLD));
	TEST_ERRNO(kill(-cpid, SIGCHLD), ESRCH);

	TEST_RES(wait(&status),
		 _ret == cpid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(kill_dead_group)
{
	pid_t ppid, cpid;
	int status;

	ppid = TEST_SUCC(getpid());
	cpid = TEST_SUCC(fork());
	if (cpid == 0) {
		CHECK(setpgrp());
		exit(EXIT_SUCCESS);
	}
	usleep(200 * 1000);

	TEST_SUCC(kill(ppid, SIGCHLD));
	TEST_SUCC(kill(-ppid, SIGCHLD));

	// Killing dead process groups will succeed.
	TEST_SUCC(kill(cpid, SIGCHLD));
	TEST_SUCC(kill(-cpid, SIGCHLD));

	TEST_RES(wait(&status),
		 _ret == cpid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

static void *background_thread(void *data)
{
	sleep(3600);
	return NULL;
}

FN_TEST(kill_dead_thread)
{
	pid_t cpid;
	int status;

	cpid = TEST_SUCC(fork());
	if (cpid == 0) {
		pthread_t tid;
		CHECK_WITH(pthread_create(&tid, NULL, background_thread, NULL),
			   _ret == 0);
		syscall(SYS_exit, 0);
	}
	usleep(200 * 1000);

	// Killing dead threads will succeed.
	TEST_SUCC(kill(cpid, SIGCHLD));
	TEST_SUCC(tgkill(cpid, cpid, SIGCHLD));
	TEST_SUCC(syscall(SYS_tkill, cpid, SIGCHLD));

	TEST_SUCC(kill(cpid, SIGKILL));
	TEST_RES(wait(&status), _ret == cpid && WIFSIGNALED(status) &&
					WTERMSIG(status) == SIGKILL);
}
END_TEST()

static volatile sig_atomic_t continued;

static void handle_cont(int sig)
{
	continued++;
}

// Bound both waits so a lost SIGCONT fails the test instead of hanging it.
static int wait_for_child(pid_t pid)
{
	int status;

	for (int i = 0; i < 200; i++) {
		if (CHECK(waitpid(pid, &status, WUNTRACED | WNOHANG)) == pid)
			return status;
		usleep(10000);
	}

	CHECK(kill(pid, SIGKILL));
	CHECK(waitpid(pid, &status, 0));
	return status;
}

enum resume_method { PROCESS, THREAD, TRACED };

static int resume_child(enum resume_method method)
{
	pid_t pid = CHECK(fork());
	if (pid == 0) {
		sigset_t set, pending;

		CHECK(sigemptyset(&set));
		CHECK(sigaddset(&set, SIGCONT));
		CHECK(sigprocmask(SIG_BLOCK, &set, NULL));
		CHECK_WITH(signal(SIGCONT, handle_cont), _ret != SIG_ERR);
		if (method == TRACED)
			CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));

		CHECK(kill(getpid(), SIGSTOP));
		CHECK(sigpending(&pending));
		if (continued || !sigismember(&pending, SIGCONT))
			_exit(1);
		// Unblocking under ptrace would cause another signal-delivery-stop.
		if (method == TRACED)
			_exit(0);
		CHECK(sigprocmask(SIG_UNBLOCK, &set, NULL));
		_exit(continued != 1);
	}

	int status = wait_for_child(pid);
	if (!WIFSTOPPED(status) || WSTOPSIG(status) != SIGSTOP)
		return 0;

	if (method == THREAD)
		CHECK(tgkill(pid, pid, SIGCONT));
	else
		CHECK(kill(pid, SIGCONT));

	// The tracer holds SIGSTOP between dequeue and its default action.
	// Passing it through must not undo the intervening SIGCONT.
	if (method == TRACED)
		CHECK(ptrace(PTRACE_CONT, pid, 0, SIGSTOP));

	status = wait_for_child(pid);
	if (WIFSTOPPED(status)) {
		CHECK(kill(pid, SIGKILL));
		CHECK(waitpid(pid, &status, 0));
		return 0;
	}
	return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

FN_TEST(blocked_sigcont)
{
	TEST_RES(resume_child(PROCESS), _ret);
	TEST_RES(resume_child(THREAD), _ret);
}
END_TEST()

FN_TEST(sigcont_cancels_dequeued_stop)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);
	TEST_RES(resume_child(TRACED), _ret);
}
END_TEST()

FN_TEST(discard_opposite_signals)
{
	sigset_t set, pending, old;
	pid_t pid = CHECK(getpid());

	CHECK(sigemptyset(&set));
	CHECK(sigaddset(&set, SIGTSTP));
	CHECK(sigaddset(&set, SIGTTIN));
	CHECK(sigaddset(&set, SIGTTOU));
	CHECK(sigaddset(&set, SIGCONT));
	CHECK(sigprocmask(SIG_BLOCK, &set, &old));

	// A process-directed SIGCONT also cancels thread-directed stops.
	CHECK(kill(pid, SIGTSTP));
	CHECK(tgkill(pid, pid, SIGTTIN));
	CHECK(tgkill(pid, pid, SIGTTOU));
	CHECK(kill(pid, SIGCONT));
	CHECK(sigpending(&pending));
	TEST_RES(sigismember(&pending, SIGTSTP), _ret == 0);
	TEST_RES(sigismember(&pending, SIGTTIN), _ret == 0);
	TEST_RES(sigismember(&pending, SIGTTOU), _ret == 0);
	TEST_RES(sigismember(&pending, SIGCONT), _ret == 1);

	// A stop must cancel pending SIGCONT in both queues.
	CHECK(tgkill(pid, pid, SIGCONT));
	CHECK(tgkill(pid, pid, SIGTSTP));
	CHECK(sigpending(&pending));
	TEST_RES(sigismember(&pending, SIGCONT), _ret == 0);
	TEST_RES(sigismember(&pending, SIGTSTP), _ret == 1);

	// Drain even on failure so a leftover stop cannot suspend the test.
	while (sigtimedwait(&set, NULL, &(struct timespec){ 0 }) > 0)
		;
	CHECK(sigprocmask(SIG_SETMASK, &old, NULL));
}
END_TEST()
