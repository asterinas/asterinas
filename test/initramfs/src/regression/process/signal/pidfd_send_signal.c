// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <pthread.h>
#include <signal.h>
#include <unistd.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <fcntl.h>

#include "../../common/test.h"

// Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/linux/fcntl.h#L110>.
#define PIDFD_SELF_THREAD -10000
#define PIDFD_SELF_THREAD_GROUP -10001

// Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/linux/pidfd.h#L20>
#define PIDFD_SIGNAL_THREAD_GROUP (1UL << 1)
#define PIDFD_SIGNAL_PROCESS_GROUP (1UL << 2)

static const int sig = SIGUSR1;

static int pidfd_open(pid_t pid, unsigned int flags)
{
	return syscall(SYS_pidfd_open, pid, flags);
}

static int pidfd_send_signal(int pidfd, int sig, siginfo_t *info,
			     unsigned int flags)
{
	return syscall(SYS_pidfd_send_signal, pidfd, sig, info, flags);
}

static void setup_test_siginfo(siginfo_t *info, int sig, int si_code)
{
	memset(info, 0, sizeof(*info));
	info->si_signo = sig;
	info->si_code = si_code;
	info->si_pid = getpid();
	info->si_uid = getuid();
}

/* ==========================
 *    Tests for processes
 * ========================== */

struct target_process {
	pid_t pid;
	int pidfd;
	int control_fd;
};

static struct target_process start_target(void)
{
	int fds[2];
	ASSERT_SUCC(pipe(fds));

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		char byte;
		ASSERT_SUCC(close(fds[1]));
		// EOF releases the child even if the parent exits unexpectedly.
		ASSERT_RES(read(fds[0], &byte, 1), _ret == 0);
		_exit(0);
	}

	ASSERT_SUCC(close(fds[0]));
	return (struct target_process){ .pid = pid,
					.pidfd =
						ASSERT_SUCC(pidfd_open(pid, 0)),
					.control_fd = fds[1] };
}

static int finish_target(struct target_process target)
{
	int status;
	ASSERT_SUCC(close(target.pidfd));
	ASSERT_SUCC(close(target.control_fd));
	ASSERT_RES(waitpid(target.pid, &status, 0), _ret == target.pid);
	return status;
}

FN_TEST(pidfd_send_signal_errnos)
{
	struct target_process target = start_target();
	siginfo_t siginfo;

	setup_test_siginfo(&siginfo, sig, SI_USER);
	ASSERT_ERRNO(pidfd_send_signal(target.pidfd, sig, &siginfo,
				       PIDFD_SIGNAL_PROCESS_GROUP),
		     EPERM);

	setup_test_siginfo(&siginfo, sig, -666);
	ASSERT_ERRNO(pidfd_send_signal(target.pidfd, sig + 1, &siginfo, 0),
		     EINVAL);

	ASSERT_RES(finish_target(target),
		   WIFEXITED(_ret) && WEXITSTATUS(_ret) == 0);
}

FN_TEST(pidfd_send_signal_process)
{
	struct target_process target = start_target();
	siginfo_t siginfo;

	setup_test_siginfo(&siginfo, sig, -666);
	ASSERT_SUCC(pidfd_send_signal(target.pidfd, sig, &siginfo, 0));
	ASSERT_RES(finish_target(target),
		   WIFSIGNALED(_ret) && WTERMSIG(_ret) == sig);
}

/* ==========================
 *   Tests for NULL siginfo
 * ========================== */

FN_TEST(pidfd_send_signal_null_info)
{
	struct target_process target = start_target();

	ASSERT_SUCC(pidfd_send_signal(target.pidfd, SIGTERM, NULL, 0));
	ASSERT_RES(finish_target(target),
		   WIFSIGNALED(_ret) && WTERMSIG(_ret) == SIGTERM);
}

/* ==========================
 *  Tests for null signal (0)
 * ========================== */

FN_TEST(pidfd_send_signal_null_signal)
{
	struct target_process target = start_target();

	// Signal 0 is a null signal used for permission/existence checks
	ASSERT_SUCC(pidfd_send_signal(target.pidfd, 0, NULL, 0));
	ASSERT_RES(finish_target(target),
		   WIFEXITED(_ret) && WEXITSTATUS(_ret) == 0);
}

/* ==========================
 *  Tests for `PIDFD_SELF_*`
 * ========================== */

// PIDFD_SELF_THREAD/PIDFD_SELF_THREAD_GROUP won't work with
// PIDFD_SIGNAL_PROCESS_GROUP unless the current process is
// the process group leader.
FN_TEST(pidfd_send_signal_self_process_group)
{
	pid_t pid;
	int stat;

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		siginfo_t siginfo;
		setup_test_siginfo(&siginfo, SIGTERM, -666);

		ASSERT_RES(pidfd_send_signal(PIDFD_SELF_THREAD, SIGTERM,
					     &siginfo,
					     PIDFD_SIGNAL_PROCESS_GROUP),
			   _ret == -1 && errno == ESRCH);
		ASSERT_RES(pidfd_send_signal(PIDFD_SELF_THREAD_GROUP, SIGTERM,
					     &siginfo,
					     PIDFD_SIGNAL_PROCESS_GROUP),
			   _ret == -1 && errno == ESRCH);

		exit(0);
	}

	ASSERT_RES(waitpid(pid, &stat, 0),
		   _ret == pid && WIFEXITED(stat) && WEXITSTATUS(stat) == 0);
}

static void *pidfd_send_signal_self_child_thread(void *arg)
{
	siginfo_t siginfo;
	setup_test_siginfo(&siginfo, SIGTERM, -666);

	ASSERT_RES(pidfd_send_signal(PIDFD_SELF_THREAD, SIGTERM, &siginfo,
				     PIDFD_SIGNAL_THREAD_GROUP),
		   _ret == 0);

	return NULL;
}

// PIDFD_SELF_THREAD will work with PIDFD_SIGNAL_THREAD_GROUP
// even if the current thread is not the thread group leader.
FN_TEST(pidfd_send_signal_self_thread_group)
{
	pid_t pid;
	int stat;
	pthread_t thread;

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_RES(pthread_create(&thread, NULL,
					  &pidfd_send_signal_self_child_thread,
					  NULL),
			   _ret == 0);
		ASSERT_RES(pthread_join(thread, NULL), _ret == 0);

		exit(0);
	}

	ASSERT_RES(waitpid(pid, &stat, 0), _ret == pid && WIFSIGNALED(stat) &&
						   WTERMSIG(stat) == SIGTERM);
}

static void *pidfd_send_signal_self_process_group_child_thread(void *arg)
{
	siginfo_t siginfo;
	setup_test_siginfo(&siginfo, SIGTERM, -666);

	ASSERT_RES(pidfd_send_signal(PIDFD_SELF_THREAD, SIGTERM, &siginfo,
				     PIDFD_SIGNAL_PROCESS_GROUP),
		   _ret == -1 && errno == ESRCH);

	return NULL;
}

// PIDFD_SELF_THREAD won't work with PIDFD_SIGNAL_PROCESS_GROUP
// unless the current process is the process group leader and
// the current thread is the main thread.
FN_TEST(pidfd_send_signal_self_process_group_non_main_thread)
{
	pid_t pid;
	int stat;
	pthread_t thread;

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_SUCC(setpgid(0, 0));

		ASSERT_RES(
			pthread_create(
				&thread, NULL,
				pidfd_send_signal_self_process_group_child_thread,
				NULL),
			_ret == 0);
		ASSERT_RES(pthread_join(thread, NULL), _ret == 0);

		exit(0);
	}

	ASSERT_RES(waitpid(pid, &stat, 0),
		   _ret == pid && WIFEXITED(stat) && WEXITSTATUS(stat) == 0);
}

// FIXME: Enable thread tests once pidfd for threads is supported
#ifndef __asterinas__
/* ==========================
 *     Tests for threads
 * ========================== */

struct thread_target {
	pthread_barrier_t barrier;
	pid_t tid;
	sigset_t signals;
	int received;
};

static void rendezvous(struct thread_target *target)
{
	ASSERT_RES(pthread_barrier_wait(&target->barrier),
		   _ret == 0 || _ret == PTHREAD_BARRIER_SERIAL_THREAD);
}

static void *thread_func(void *arg)
{
	struct thread_target *target = arg;
	const struct timespec no_wait = { 0 };

	target->tid = syscall(SYS_gettid);
	// Publish the TID, then wait until the sender finishes both calls.
	rendezvous(target);
	rendezvous(target);

	target->received = 0;
	while (sigtimedwait(&target->signals, NULL, &no_wait) == sig)
		target->received++;

	return NULL;
}

FN_TEST(pidfd_send_signal_thread)
{
	struct thread_target target;
	sigset_t old_mask;
	pthread_t thread;
	char path[256];
	int proc_fd, proc_task_fd;
	siginfo_t siginfo;

	// Block `sig` in both threads so it stays pending until the worker
	// dequeues it.
	ASSERT_SUCC(sigemptyset(&target.signals));
	ASSERT_SUCC(sigaddset(&target.signals, sig));
	ASSERT_SUCC(sigprocmask(SIG_BLOCK, &target.signals, &old_mask));

	ASSERT_SUCC(pthread_barrier_init(&target.barrier, NULL, 2));
	ASSERT_SUCC(pthread_create(&thread, NULL, thread_func, &target));
	rendezvous(&target);

	snprintf(path, sizeof(path), "/proc/%d/", target.tid);
	proc_fd = ASSERT_SUCC(open(path, O_DIRECTORY | O_CLOEXEC));

	snprintf(path, sizeof(path), "/proc/%d/task/%d", getpid(), target.tid);
	proc_task_fd = ASSERT_SUCC(open(path, O_DIRECTORY | O_CLOEXEC));

	setup_test_siginfo(&siginfo, sig, -666);
	ASSERT_ERRNO(pidfd_send_signal(proc_task_fd, sig, &siginfo, 0), EBADF);
	ASSERT_SUCC(pidfd_send_signal(proc_fd, sig, &siginfo, 0));

	rendezvous(&target);
	ASSERT_SUCC(pthread_join(thread, NULL));
	ASSERT_RES(target.received, _ret == 1);

	ASSERT_SUCC(sigprocmask(SIG_SETMASK, &old_mask, NULL));
	ASSERT_SUCC(pthread_barrier_destroy(&target.barrier));
	ASSERT_SUCC(close(proc_fd));
	ASSERT_SUCC(close(proc_task_fd));
}
#endif
