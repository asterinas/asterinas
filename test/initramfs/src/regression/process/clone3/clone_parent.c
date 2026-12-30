// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <linux/sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <sched.h>
#include <fcntl.h>
#include "../../common/test.h"

pid_t sys_clone3(struct clone_args *args)
{
	return syscall(SYS_clone3, args, sizeof(struct clone_args));
}

FN_TEST(clone_process)
{
	pid_t pid = getpid();
	ASSERT_ERRNO(wait4(-1, NULL, 0, NULL), ECHILD);

	pid_t child_pid = ASSERT_SUCC(fork());

	if (child_pid == 0) {
		// Child process
		ASSERT_RES(getppid(), _ret == pid);

		// CLONE_PARENT cannot be used if exit_signal is not 0
		struct clone_args args = { .flags = CLONE_PARENT,
					   .exit_signal = SIGCHLD };
		ASSERT_ERRNO(sys_clone3(&args), EINVAL);

		args.exit_signal = 0;

		// Check process group and session
		pid_t sid = ASSERT_SUCC(setsid());
		pid_t pgid = ASSERT_SUCC(getpgrp());
		pid_t grandchild_pid = ASSERT_SUCC(sys_clone3(&args));
		if (grandchild_pid == 0) {
			// Grandchild process 1
			ASSERT_RES(getppid(), _ret == pid);
			ASSERT_RES(getpgrp(), _ret == pgid);
			ASSERT_RES(getsid(0), _ret == sid);
			exit(EXIT_SUCCESS);
		}

		// Check files
		int pipefds[2];
		ASSERT_SUCC(pipe(pipefds));
		grandchild_pid = ASSERT_SUCC(sys_clone3(&args));
		if (grandchild_pid == 0) {
			// Grandchild process 2
			ASSERT_SUCC(close(pipefds[0]));
			char buf[1] = { 'a' };
			ASSERT_RES(write(pipefds[1], buf, 1), _ret == 1);
			exit(EXIT_SUCCESS);
		}

		ASSERT_SUCC(close(pipefds[1]));
		char buf[1];
		ASSERT_RES(read(pipefds[0], buf, 1),
			   _ret == 1 && buf[0] == 'a');

		// Check child subreaper
		ASSERT_SUCC(prctl(PR_SET_CHILD_SUBREAPER, 1));
		int subreaper = 0;
		ASSERT_RES(prctl(PR_GET_CHILD_SUBREAPER, &subreaper),
			   subreaper == 1);
		grandchild_pid = ASSERT_SUCC(sys_clone3(&args));
		if (grandchild_pid == 0) {
			// Grandchild process 3
			ASSERT_RES(prctl(PR_GET_CHILD_SUBREAPER, &subreaper),
				   subreaper == 0);
			exit(EXIT_SUCCESS);
		}

		ASSERT_ERRNO(wait4(-1, NULL, 0, NULL), ECHILD);
		exit(EXIT_SUCCESS);
	}

	// Parent process
	int status = 0;
	ASSERT_RES(wait4(-1, &status, 0, NULL),
		   WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_RES(wait4(-1, &status, 0, NULL),
		   WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_RES(wait4(-1, &status, 0, NULL),
		   WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_RES(wait4(-1, &status, 0, NULL),
		   WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_ERRNO(wait4(-1, NULL, 0, NULL), ECHILD);
}

int pipefds[2];
// A stack for the new thread
#define STACK_SIZE (1024 * 1024) // 1MB stack
char child_stack[2][STACK_SIZE];

int child_function(void *arg)
{
	char buf[1] = { 'a' };
	// Without CLONE_SETTLS, both threads share `errno`.
	// Restoring it after `write()` could overwrite the reader's value.
	ASSERT(write(pipefds[1], buf, 1) == 1);
	return 0;
}

FN_TEST(clone_thread)
{
	char buf[1] = { 0 };
	ASSERT_SUCC((pipe(pipefds)));

	// Clone
	ASSERT_SUCC(clone(
		child_function, child_stack[0] + STACK_SIZE,
		CLONE_PARENT | CLONE_THREAD | CLONE_VM | CLONE_SIGHAND, NULL));
	ASSERT_RES(read(pipefds[0], buf, 1), _ret == 1 && buf[0] == 'a');

	// Clone
	ASSERT_SUCC(clone(child_function, child_stack[1] + STACK_SIZE,
			  CLONE_PARENT | CLONE_THREAD | CLONE_VM |
				  CLONE_SIGHAND | SIGCHLD,
			  NULL));
	ASSERT_RES(read(pipefds[0], buf, 1), _ret == 1 && buf[0] == 'a');

	// Clone3
	struct clone_args args = { .flags = CLONE_PARENT | CLONE_THREAD |
					    CLONE_VM | CLONE_SIGHAND,
				   .exit_signal = SIGCHLD };
	ASSERT_ERRNO(sys_clone3(&args), EINVAL);

	// Clone3
	args.flags = CLONE_THREAD | CLONE_VM | CLONE_SIGHAND;
	ASSERT_ERRNO(sys_clone3(&args), EINVAL);
}

// The init process in each PID namespaces can not specify the CLONE_PARENT flags.
// The whole test case is commented out since Asterinas does not support PID namespace.
// FN_TEST(clone_init_process)
// {
// 	struct clone_args args = { .flags = CLONE_NEWPID };
//
// 	int child_pid = ASSERT_SUCC(sys_clone3(&args));
//
// 	if (child_pid == 0) {
// 		// Child process
// 		ASSERT_RES(getpid(), _ret == 1);
//
// 		args.flags = CLONE_PARENT;
// 		ASSERT_ERRNO(sys_clone3(&args), EINVAL);
//
// 		args.flags = CLONE_PARENT | CLONE_THREAD | CLONE_VM |
// 			     CLONE_SIGHAND;
// 		ASSERT_ERRNO(sys_clone3(&args), EINVAL);
//
// 		exit(EXIT_SUCCESS);
// 	}
//
// 	int status = 0;
// 	ASSERT_RES(wait4(-1, &status, 0, NULL),
// 		 _ret == child_pid && WIFEXITED(status) &&
// 			 WEXITSTATUS(status) == EXIT_SUCCESS);
// 	ASSERT_ERRNO(wait4(-1, NULL, 0, NULL), ECHILD);
// }
