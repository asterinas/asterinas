// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sched.h>
#include <signal.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/wait.h>
#include <sys/user.h>
#include <unistd.h>

#include "../../common/test.h"
#include "../../common/by_subsystem/yama_ptrace_scope.h"

FN_TEST(ptrace_exit_kill)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int pid_pipe[2];
	ASSERT_SUCC(prctl(PR_SET_CHILD_SUBREAPER, 1));
	ASSERT_SUCC(pipe(pid_pipe));

	pid_t tracer_pid = ASSERT_SUCC(fork());
	if (tracer_pid == 0) {
		int status;

		ASSERT_SUCC(close(pid_pipe[0]));
		pid_t tracer = getpid();
		pid_t tracee_pid = ASSERT_SUCC(fork());
		if (tracee_pid == 0) {
			// Send the PID directly to the subreaper so it can find
			// the tracee even if the tracer exits early.
			tracee_pid = getpid();
			ASSERT_RES(write(pid_pipe[1], &tracee_pid,
					 sizeof(tracee_pid)),
				   _ret == sizeof(tracee_pid));
			ASSERT_SUCC(close(pid_pipe[1]));
			ASSERT_SUCC(ptrace(PTRACE_TRACEME, 0, 0, 0));
			ASSERT_SUCC(raise(SIGSTOP));
			// If PTRACE_O_EXITKILL fails, exit when the tracer dies.
			// The subreaper can then report the missing SIGKILL.
			do {
				sleep(1);
			} while (getppid() == tracer);
			_exit(EXIT_FAILURE);
		}

		ASSERT_SUCC(close(pid_pipe[1]));

		ASSERT_RES(waitpid(tracee_pid, &status, 0),
			   _ret == tracee_pid && WIFSTOPPED(status) &&
				   WSTOPSIG(status) == SIGSTOP);
		ASSERT_SUCC(ptrace(PTRACE_SETOPTIONS, tracee_pid, 0,
				   PTRACE_O_EXITKILL));
		ASSERT_SUCC(ptrace(PTRACE_CONT, tracee_pid, 0, 0));
		_exit(0);
	}

	ASSERT_SUCC(close(pid_pipe[1]));
	pid_t tracee_pid;
	ASSERT_RES(read(pid_pipe[0], &tracee_pid, sizeof(tracee_pid)),
		   _ret == sizeof(tracee_pid));
	ASSERT_SUCC(close(pid_pipe[0]));

	int tracer_status, status;
	ASSERT_RES(waitpid(tracer_pid, &tracer_status, 0), _ret == tracer_pid);
	bool ok = WIFEXITED(tracer_status) && WEXITSTATUS(tracer_status) == 0;
	if (!ok) {
		// If we adopted the tracee before `PTRACE_TRACEME`,
		// `waitpid()` may report a stop instead of an exit.
		pid_t waited = waitpid(tracee_pid, &status, WNOHANG);
		if (waited == 0 ||
		    (waited == tracee_pid && WIFSTOPPED(status))) {
			ASSERT_SUCC(kill(tracee_pid, SIGKILL));
			ASSERT_RES(waitpid(tracee_pid, &status, 0),
				   _ret == tracee_pid && WIFSIGNALED(status) &&
					   WTERMSIG(status) == SIGKILL);
		}
	}
	ASSERT(ok);
	ASSERT_RES(waitpid(tracee_pid, &status, 0),
		   _ret == tracee_pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
}

FN_TEST(ptrace_setoptions_validation)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		ASSERT_SUCC(ptrace(PTRACE_TRACEME, 0, 0, 0));
		ASSERT_SUCC(raise(SIGSTOP));
		for (;;) {
			pause();
		}
		_exit(-1);
	}

	int status;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	ASSERT_ERRNO(ptrace(PTRACE_SETOPTIONS, pid, 0, 1ul << 31), EINVAL);
	ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	ASSERT_ERRNO(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEEXIT),
		     ESRCH);
	ASSERT_SUCC(kill(pid, SIGKILL));
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		ASSERT_SUCC(raise(SIGSTOP));
		_exit(-1);
	}

	ASSERT_RES(waitpid(pid, &status, WUNTRACED),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	ASSERT_ERRNO(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEEXIT),
		     ESRCH);
	ASSERT_SUCC(kill(pid, SIGKILL));
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
}

static int ptrace_event_status(int event)
{
	return SIGTRAP | (event << 8);
}

#define PTRACE_SETOPTIONS_TEST(name, tracee_fn)                               \
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);              \
	pid_t pid = ASSERT_SUCC(fork());                                      \
	if (pid == 0) {                                                       \
		die_with_worker();                                            \
		ASSERT_SUCC(ptrace(PTRACE_TRACEME, 0, 0, 0));                 \
		ASSERT_SUCC(raise(SIGSTOP));                                  \
		tracee_fn();                                                  \
		_exit(-1);                                                    \
	}                                                                     \
                                                                              \
	int status;                                                           \
	unsigned long eventmsg;                                               \
	siginfo_t si;                                                         \
	ASSERT_RES(waitpid(pid, &status, 0),                                  \
		   _ret == pid && WIFSTOPPED(status) &&                       \
			   WSTOPSIG(status) == SIGSTOP);                      \
	ASSERT_SUCC(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACE##name)); \
	ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));                          \
                                                                              \
	int event_status = ptrace_event_status(PTRACE_EVENT_##name);          \
	ASSERT_RES(waitpid(pid, &status, 0),                                  \
		   _ret == pid && WIFSTOPPED(status) &&                       \
			   (status >> 8) == event_status);                    \
	ASSERT_RES(ptrace(PTRACE_GETSIGINFO, pid, 0, &si),                    \
		   si.si_signo == SIGTRAP && si.si_code == event_status &&    \
			   si.si_pid == pid && si.si_uid == getuid());        \
	ASSERT_SUCC(ptrace(PTRACE_GETEVENTMSG, pid, 0, &eventmsg));

#define CLEANUP_CHILD()                                \
	ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));   \
	ASSERT_RES(waitpid(pid, &status, 0),           \
		   _ret == pid && WIFEXITED(status) && \
			   WEXITSTATUS(status) == 0);

static void tracee_exec(void)
{
	char *const argv[] = { "/bin/true", NULL };
	char *const envp[] = { NULL };
	ASSERT_SUCC(execve("/bin/true", argv, envp));
	_exit(-1);
}

FN_TEST(ptrace_trace_exec)
{
	PTRACE_SETOPTIONS_TEST(EXEC, tracee_exec);

	ASSERT(eventmsg == pid);
	CLEANUP_CHILD();
}

static void tracee_exit(void)
{
	_exit(0);
}

FN_TEST(ptrace_trace_exit)
{
	PTRACE_SETOPTIONS_TEST(EXIT, tracee_exit);

	// Confirm the tracee has not yet exited at this point.
	ASSERT_RES(waitpid(pid, &status, WNOHANG), _ret == 0);
#ifdef __x86_64__
	struct user_regs_struct regs = { 0 };
	ASSERT_SUCC(ptrace(PTRACE_GETREGS, pid, 0, &regs));
#endif

	ASSERT(WIFEXITED(eventmsg) && WEXITSTATUS(eventmsg) == 0);
	CLEANUP_CHILD();
}

// TODO: Support clone-family ptrace events and remove this guard.
#ifndef __asterinas__

#define CLEANUP_GRAND_CHILD(notify_sig)                               \
	pid_t grand_child = eventmsg;                                 \
	ASSERT_RES(waitpid(grand_child, &status, 0),                  \
		   _ret == grand_child && WIFSTOPPED(status) &&       \
			   WSTOPSIG(status) == SIGSTOP);              \
	ASSERT_SUCC(ptrace(PTRACE_CONT, grand_child, 0, 0));          \
	ASSERT_RES(waitpid(grand_child, &status, 0),                  \
		   _ret == grand_child && WIFEXITED(status) &&        \
			   WEXITSTATUS(status) == 0);                 \
	if (notify_sig) {                                             \
		ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));          \
		ASSERT_RES(waitpid(pid, &status, 0),                  \
			   _ret == pid && WIFSTOPPED(status) &&       \
				   WSTOPSIG(status) == (notify_sig)); \
	}

static void tracee_fork(void)
{
	ASSERT_SUCC(fork());
	_exit(0);
}

FN_TEST(ptrace_trace_fork)
{
	PTRACE_SETOPTIONS_TEST(FORK, tracee_fork);

	CLEANUP_GRAND_CHILD(SIGCHLD);
	CLEANUP_CHILD();
}

static int clone_child_fn(void *arg)
{
	return 0;
}

#define STACK_SIZE (1 << 20)
static void tracee_clone_process(void)
{
	static char child_stack[STACK_SIZE];
	ASSERT_SUCC(
		clone(clone_child_fn, child_stack + STACK_SIZE, SIGUSR1, NULL));
	_exit(0);
}

static void tracee_clone_thread(void)
{
	static char child_stack[STACK_SIZE];
	ASSERT_SUCC(clone(
		clone_child_fn, child_stack + STACK_SIZE,
		CLONE_PARENT | CLONE_THREAD | CLONE_VM | CLONE_SIGHAND, NULL));
	_exit(0);
}
#undef STACK_SIZE

FN_TEST(ptrace_trace_clone_process)
{
	PTRACE_SETOPTIONS_TEST(CLONE, tracee_clone_process);

	CLEANUP_GRAND_CHILD(SIGUSR1);
	CLEANUP_CHILD();
}

FN_TEST(ptrace_trace_clone_thread)
{
	PTRACE_SETOPTIONS_TEST(CLONE, tracee_clone_thread);

	CLEANUP_GRAND_CHILD(0);
	CLEANUP_CHILD();
}

static void tracee_vfork(void)
{
	pid_t pid = vfork();
	if (pid == 0)
		_exit(0);
	ASSERT(pid > 0);
	_exit(0);
}

FN_TEST(ptrace_trace_vfork)
{
	PTRACE_SETOPTIONS_TEST(VFORK, tracee_vfork);

	CLEANUP_GRAND_CHILD(SIGCHLD);
	CLEANUP_CHILD();
}

FN_TEST(ptrace_trace_vfork_both)
{
#define PTRACE_O_TRACEVFORK_BOTH (PTRACE_O_TRACEVFORK | PTRACE_O_TRACEVFORKDONE)
// The first ptrace-event-stop is PTRACE_EVENT_VFORK.
#define PTRACE_EVENT_VFORK_BOTH PTRACE_EVENT_VFORK
	PTRACE_SETOPTIONS_TEST(VFORK_BOTH, tracee_vfork);
#undef PTRACE_O_TRACEVFORK_BOTH
#undef PTRACE_EVENT_VFORK_BOTH

	pid_t grand_child = eventmsg;
	ASSERT_RES(waitpid(grand_child, &status, 0),
		   _ret == grand_child && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	ASSERT_SUCC(ptrace(PTRACE_CONT, grand_child, 0, 0));
	ASSERT_RES(waitpid(grand_child, &status, 0),
		   _ret == grand_child && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 0);

	ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	int vfork_done_status = ptrace_event_status(PTRACE_EVENT_VFORK_DONE);
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSTOPPED(status) &&
			   (status >> 8) == vfork_done_status);
	ASSERT_RES(ptrace(PTRACE_GETSIGINFO, pid, 0, &si),
		   si.si_signo == SIGTRAP && si.si_code == vfork_done_status &&
			   si.si_pid == pid && si.si_uid == getuid());
	ASSERT_RES(ptrace(PTRACE_GETEVENTMSG, pid, 0, &eventmsg),
		   eventmsg == grand_child);

	ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGCHLD);

	CLEANUP_CHILD();
}

#endif
