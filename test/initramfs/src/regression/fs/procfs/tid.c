// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

struct tid_test_context {
	int ready_pipe[2];
	int exit_pipe[2];
	pid_t tid;
};

static void print_command(char *command, size_t command_len, const char *format,
			  int id)
{
	CHECK_WITH(snprintf(command, command_len, format, id),
		   _ret > 0 && (size_t)_ret < command_len);
}

static void *thread_fn(void *arg)
{
	struct tid_test_context *context = arg;
	char ch;

	context->tid = CHECK(syscall(SYS_gettid));
	CHECK_WITH(write(context->ready_pipe[1], "R", 1), _ret == 1);
	CHECK_WITH(read(context->exit_pipe[0], &ch, 1), _ret == 1 && ch == 'X');

	return NULL;
}

static void check_children(pid_t tid, pid_t expected);

/* Check adoption in the new program before running any other tests. */
FN_SETUP(check_children_after_exec)
{
	const char *value = getenv("PROCFS_EXEC_CHILD_PID");
	if (!value)
		return;

	pid_t child = CHECK_WITH(atoi(value), _ret > 0);
	check_children(getpid(), child);
	CHECK_WITH(waitpid(child, NULL, 0), _ret == child);
	check_children(getpid(), 0);
	_exit(0);
}
END_SETUP()

FN_TEST(proc_root_tid_entry)
{
	struct tid_test_context context = {
		.ready_pipe = { -1, -1 },
		.exit_pipe = { -1, -1 },
		.tid = -1,
	};
	char command[128];
	char ch;
	struct stat first;
	struct stat second;
	pthread_t thread;
	pid_t pid = TEST_SUCC(getpid());

	/* Keep a non-leader thread alive while probing its procfs entry. */
	TEST_SUCC(pipe(context.ready_pipe));
	TEST_SUCC(pipe(context.exit_pipe));
	TEST_SUCC(pthread_create(&thread, NULL, thread_fn, &context));
	TEST_RES(read(context.ready_pipe[0], &ch, 1),
		 _ret == 1 && ch == 'R' && context.tid > 0 &&
			 context.tid != pid);

	/* /proc/<tid> exists while the non-leader thread is alive. */
	print_command(command, sizeof(command), "ls /proc/%d > /dev/null",
		      context.tid);
	TEST_RES(system(command), _ret == 0);

	/* Repeated lookups of the live /proc/<tid> entry resolve to one inode. */
	print_command(command, sizeof(command), "/proc/%d", context.tid);
	TEST_SUCC(stat(command, &first));
	TEST_RES(stat(command, &second), first.st_ino == second.st_ino);

	/* The non-leader tid is directly lookable but not listed in /proc. */
	print_command(command, sizeof(command),
		      "ls /proc -al | grep ' %d$' > /dev/null", context.tid);
	TEST_RES(system(command), _ret != 0);

	/* The process leader remains listed in /proc. */
	print_command(command, sizeof(command),
		      "ls /proc -al | grep ' %d$' > /dev/null", pid);
	TEST_RES(system(command), _ret == 0);

	/* Release the thread after all /proc/<tid> observations are done. */
	TEST_RES(write(context.exit_pipe[1], "X", 1), _ret == 1);
	TEST_SUCC(pthread_join(thread, NULL));
	TEST_SUCC(close(context.ready_pipe[0]));
	TEST_SUCC(close(context.ready_pipe[1]));
	TEST_SUCC(close(context.exit_pipe[0]));
	TEST_SUCC(close(context.exit_pipe[1]));
}
END_TEST()

static void check_children(pid_t tid, pid_t expected)
{
	char path[64], buf[32], want[32] = { 0 };
	int len = 0;

	print_command(path, sizeof(path), "/proc/self/task/%d/children", tid);
	if (expected)
		len = CHECK_WITH(snprintf(want, sizeof(want), "%d ", expected),
				 _ret > 0 && (size_t)_ret < sizeof(want));

	int fd = CHECK(open(path, O_RDONLY));
	/* Split the PID and trailing space across reads. */
	for (int i = 0; i < len; i++)
		CHECK_WITH(read(fd, &buf[i], 1),
			   _ret == 1 && buf[i] == want[i]);
	CHECK_WITH(read(fd, buf, sizeof(buf)), _ret == 0);
	CHECK(close(fd));
}

struct worker_child {
	pid_t tid;
	pid_t pid;
};

static void *fork_from_worker(void *arg)
{
	struct worker_child *result = arg;
	pid_t child = CHECK(fork());
	if (!child)
		_exit(0);

	result->tid = CHECK(syscall(SYS_gettid));
	result->pid = child;
	check_children(result->tid, child);
	check_children(getpid(), 0);
	return NULL;
}

FN_TEST(proc_children_follow_parent_thread)
{
	pthread_t worker;
	struct worker_child result;
	char path[64];
	siginfo_t info;

	TEST_ERRNO(access("/proc/self/children", F_OK), ENOENT);
	CHECK_WITH(pthread_create(&worker, NULL, fork_from_worker, &result),
		   _ret == 0);
	CHECK_WITH(pthread_join(worker, NULL), _ret == 0);

	/* Linux can clear the join futex before reparenting children. */
	print_command(path, sizeof(path), "/proc/self/task/%d", result.tid);
	for (int i = 0; i < 1000 && access(path, F_OK) == 0; i++)
		usleep(1000);
	CHECK_WITH(access(path, F_OK), _ret == -1 && errno == ENOENT);

	/* The surviving leader adopts the worker's unreaped child. */
	pid_t child = result.pid;
	CHECK_WITH(waitid(P_PID, child, &info, WEXITED | WNOWAIT),
		   _ret == 0 && info.si_pid == child);
	check_children(getpid(), child);
	TEST_RES(waitpid(child, NULL, 0), _ret == child);
	check_children(getpid(), 0);
}
END_TEST()

static void *fork_before_exec(void *arg)
{
	int fd = *(int *)arg;
	pid_t child = CHECK(fork());
	if (!child)
		_exit(0);

	CHECK_WITH(write(fd, &child, sizeof(child)), _ret == sizeof(child));
	/* Stay alive until exec terminates this thread. */
	for (;;)
		pause();
}

FN_TEST(proc_children_adopted_on_exec)
{
	pid_t leader = CHECK(fork());
	if (!leader) {
		int ready[2];
		pthread_t worker;
		pid_t child;
		char value[32];

		CHECK(pipe(ready));
		CHECK_WITH(pthread_create(&worker, NULL, fork_before_exec,
					  &ready[1]),
			   _ret == 0);
		CHECK_WITH(read(ready[0], &child, sizeof(child)),
			   _ret == sizeof(child));
		CHECK(close(ready[0]));
		CHECK(close(ready[1]));
		CHECK(snprintf(value, sizeof(value), "%d", child));
		CHECK(setenv("PROCFS_EXEC_CHILD_PID", value, 1));
		CHECK(execl("/proc/self/exe", "tid", (char *)NULL));
	}

	int status;
	TEST_RES(waitpid(leader, &status, 0), _ret == leader &&
						      WIFEXITED(status) &&
						      WEXITSTATUS(status) == 0);
}
END_TEST()
