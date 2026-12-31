// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/capability.h"
#include "../../common/test.h"
#include "../../common/yama_ptrace_scope.h"

static void exit_with_233_handler(int sig)
{
	(void)sig;
	_exit(233);
}

static void install_handler(int sig, void (*handler)(int))
{
	struct sigaction action = {
		.sa_handler = handler,
		.sa_flags = 0,
	};

	CHECK(sigemptyset(&action.sa_mask));
	CHECK(sigaction(sig, &action, NULL));
}

static int read_tracer_pid(pid_t pid)
{
	char path[64];
	char line[256];
	FILE *status_file;
	int tracer_pid = -1;

	snprintf(path, sizeof(path), "/proc/%d/status", pid);
	status_file = fopen(path, "r");
	CHECK_WITH(0, status_file != NULL);

	while (fgets(line, sizeof(line), status_file) != NULL) {
		if (strncmp(line, "TracerPid:\t", 11) == 0) {
			tracer_pid = atoi(line + 11);
			break;
		}
	}

	CHECK(fclose(status_file));
	return tracer_pid;
}

static unsigned long read_proc_mem_word(int proc_mem_fd, unsigned long addr)
{
	unsigned long value = 0;
	CHECK_WITH(pread(proc_mem_fd, &value, sizeof(value), (off_t)addr),
		   _ret == sizeof(value));
	return value;
}

FN_TEST(ptrace_attach)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		for (;;)
			pause();
	}

	TEST_ERRNO(ptrace(PTRACE_ATTACH, getpid(), 0, 0), EPERM);
	int status;
	TEST_SUCC(ptrace(PTRACE_ATTACH, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_RES(read_tracer_pid(pid), _ret == getpid());
	TEST_ERRNO(ptrace(PTRACE_ATTACH, pid, 0, 0), EPERM);
	TEST_SUCC(kill(pid, SIGUSR1));
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGUSR1);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, SIGTERM));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSIGNALED(status) &&
						   WTERMSIG(status) == SIGTERM);
}
END_TEST()

static void exec_true_handler(int sig)
{
	(void)sig;
	execl("/bin/true", "true", NULL);
	_exit(1);
}

static void *report_tid_and_pause(void *arg)
{
	int fd = *(int *)arg;
	pid_t tid = syscall(SYS_gettid);
	install_handler(SIGUSR1, exec_true_handler);
	CHECK(write(fd, &tid, sizeof(tid)));
	CHECK(close(fd));
	for (;;)
		pause();
	return NULL;
}

FN_TEST(ptrace_attach_to_worker)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int pipefd[2];
	TEST_SUCC(pipe(pipefd));
	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(close(pipefd[0]));
		pthread_t worker;
		CHECK_WITH(pthread_create(&worker, NULL, report_tid_and_pause,
					  &pipefd[1]),
			   _ret == 0);
		CHECK_WITH(pthread_join(worker, NULL), _ret == 0);
		_exit(1);
	}

	pid_t tid;
	TEST_SUCC(close(pipefd[1]));
	TEST_RES(read(pipefd[0], &tid, sizeof(tid)), _ret == sizeof(tid));
	TEST_SUCC(close(pipefd[0]));
	int status;
	TEST_SUCC(ptrace(PTRACE_ATTACH, tid, 0, 0));
	TEST_RES(waitpid(tid, &status, 0), _ret == tid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_RES(read_tracer_pid(pid), _ret == 0);
	TEST_SUCC(ptrace(PTRACE_SETOPTIONS, tid, 0, PTRACE_O_TRACEEXEC));
	TEST_SUCC(ptrace(PTRACE_CONT, tid, 0, SIGUSR1));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFSTOPPED(status) &&
			 WSTOPSIG(status) == SIGTRAP &&
			 (status >> 16) == PTRACE_EVENT_EXEC);
	unsigned long former_tid = 0;
	TEST_SUCC(ptrace(PTRACE_GETEVENTMSG, pid, 0, &former_tid));
	TEST_RES(former_tid, _ret == (unsigned long)tid);
	TEST_ERRNO(ptrace(PTRACE_CONT, tid, 0, 0), ESRCH);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_attach_grandchild_exit)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int pipefd[2];
	TEST_SUCC(pipe(pipefd));
	pid_t parent = TEST_SUCC(fork());
	if (parent == 0) {
		CHECK(close(pipefd[0]));
		pid_t child = CHECK(fork());
		if (child == 0) {
			pid_t self = getpid();
			CHECK_WITH(write(pipefd[1], &self, sizeof(self)),
				   _ret == sizeof(self));
			CHECK(close(pipefd[1]));
			for (;;)
				pause();
		}
		CHECK(close(pipefd[1]));
		int status;
		CHECK_WITH(waitpid(child, &status, 0),
			   _ret == child && WIFSIGNALED(status) &&
				   WTERMSIG(status) == SIGTERM);
		_exit(0);
	}

	pid_t tracee;
	TEST_SUCC(close(pipefd[1]));
	TEST_RES(read(pipefd[0], &tracee, sizeof(tracee)),
		 _ret == sizeof(tracee));
	TEST_SUCC(close(pipefd[0]));
	int status;
	TEST_SUCC(ptrace(PTRACE_ATTACH, tracee, 0, 0));
	TEST_RES(waitpid(tracee, &status, 0),
		 _ret == tracee && WIFSTOPPED(status) &&
			 WSTOPSIG(status) == SIGSTOP);
	TEST_SUCC(ptrace(PTRACE_CONT, tracee, 0, SIGTERM));
	TEST_RES(waitpid(tracee, &status, 0),
		 _ret == tracee && WIFSIGNALED(status) &&
			 WTERMSIG(status) == SIGTERM);
	TEST_ERRNO(waitpid(tracee, &status, WNOHANG), ECHILD);
	TEST_RES(waitpid(parent, &status, 0), _ret == parent &&
						      WIFEXITED(status) &&
						      WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_signal_stop_wait_continue)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGTERM));
		_exit(0);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGTERM);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_sigkill_interrupts_ptrace_stop)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGSTOP));
		_exit(1);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_SUCC(kill(pid, SIGKILL));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSIGNALED(status) &&
						   WTERMSIG(status) == SIGKILL);
}
END_TEST()

FN_TEST(ptrace_execve_reports_sigtrap)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(execl("/bin/true", "/bin/true", NULL));
		_exit(1);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGTRAP);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_tracer_exit_does_not_reinject_waited_signal)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int pid_pipe[2];
	TEST_SUCC(prctl(PR_SET_CHILD_SUBREAPER, 1));
	TEST_SUCC(pipe(pid_pipe));

	pid_t tracer_pid = TEST_SUCC(fork());
	if (tracer_pid == 0) {
		pid_t child_pid;
		int status = 0;

		CHECK(close(pid_pipe[0]));
		child_pid = CHECK(fork());
		if (child_pid == 0) {
			CHECK(close(pid_pipe[1]));
			CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
			CHECK(raise(SIGTERM));
			_exit(1);
		}

		CHECK(write(pid_pipe[1], &child_pid, sizeof(child_pid)));
		CHECK(close(pid_pipe[1]));
		CHECK_WITH(waitpid(child_pid, &status, 0),
			   _ret == child_pid && WIFSTOPPED(status) &&
				   WSTOPSIG(status) == SIGTERM);
		_exit(0);
	}

	pid_t tracee_pid;
	TEST_SUCC(close(pid_pipe[1]));
	TEST_RES(read(pid_pipe[0], &tracee_pid, sizeof(tracee_pid)),
		 _ret == sizeof(tracee_pid));
	TEST_SUCC(close(pid_pipe[0]));

	int status = 0;
	TEST_RES(waitpid(tracer_pid, &status, 0),
		 _ret == tracer_pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 0);
	TEST_RES(waitpid(tracee_pid, &status, 0),
		 _ret == tracee_pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 1);
}
END_TEST()

FN_TEST(ptrace_tracer_exit_reinjects_unwaited_signal)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int pid_pipe[2];
	TEST_SUCC(prctl(PR_SET_CHILD_SUBREAPER, 1));
	TEST_SUCC(pipe(pid_pipe));

	pid_t tracer_pid = TEST_SUCC(fork());
	if (tracer_pid == 0) {
		CHECK(close(pid_pipe[0]));
		pid_t tracee_pid = CHECK(fork());
		if (tracee_pid == 0) {
			CHECK(close(pid_pipe[1]));
			install_handler(SIGUSR1, exit_with_233_handler);
			CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
			CHECK(raise(SIGUSR1));
			_exit(-1);
		}

		CHECK(write(pid_pipe[1], &tracee_pid, sizeof(tracee_pid)));
		CHECK(close(pid_pipe[1]));
		// Wait for the tracee to stop on the signal without consuming it.
		siginfo_t info = { 0 };
		CHECK_WITH(waitid(P_PID, tracee_pid, &info, WSTOPPED | WNOWAIT),
			   _ret == 0 && info.si_code == CLD_TRAPPED &&
				   info.si_status == SIGUSR1);
		_exit(0);
	}

	pid_t tracee_pid;
	TEST_SUCC(close(pid_pipe[1]));
	TEST_RES(read(pid_pipe[0], &tracee_pid, sizeof(tracee_pid)),
		 _ret == sizeof(tracee_pid));
	TEST_SUCC(close(pid_pipe[0]));

	int status = 0;
	TEST_RES(waitpid(tracer_pid, &status, 0),
		 _ret == tracer_pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 0);
	TEST_RES(waitpid(tracee_pid, &status, 0),
		 _ret == tracee_pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 233);
}
END_TEST()

FN_TEST(ptrace_cont_injects_signal)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		install_handler(SIGUSR2, exit_with_233_handler);
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGUSR1));
		_exit(1);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGUSR1);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, SIGUSR2));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						   WEXITSTATUS(status) == 233);
}
END_TEST()

FN_TEST(ptrace_tracee_exit_without_stop)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		_exit(7);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 7);
}
END_TEST()

FN_TEST(ptrace_proc_pid_status_reports_tracer_pid)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		if (read_tracer_pid(getpid()) != 0) {
			_exit(1);
		}
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		if (read_tracer_pid(getpid()) != getppid()) {
			_exit(2);
		}
		CHECK(raise(SIGSTOP));
		_exit(0);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_RES(read_tracer_pid(pid), _ret == getpid());
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_invalid_op_fails_with_eio)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGSTOP));
		_exit(0);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_ERRNO(ptrace(0x3c3c3c3c, pid, 0, 0), EIO);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_double_traceme_fails_with_eperm)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		errno = 0;
		if (ptrace(PTRACE_TRACEME, 0, 0, 0) != -1 || errno != EPERM) {
			_exit(1);
		}
		_exit(0);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_cont_non_stopped_tracee_fails_with_esrch)
{
	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		sleep(30);
		_exit(0);
	}

	int status = 0;
	TEST_ERRNO(ptrace(PTRACE_CONT, pid, 0, 0), ESRCH);
	TEST_SUCC(kill(pid, SIGKILL));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSIGNALED(status));
}
END_TEST()

FN_TEST(ptrace_wait_nohang_on_running_tracee)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGSTOP));
		for (;;) {
			pause();
		}
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, WNOHANG), _ret == 0);
	TEST_SUCC(kill(pid, SIGKILL));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSIGNALED(status));
}
END_TEST()

FN_TEST(ptrace_wait_nowait_does_not_consume_ptrace_stop)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGUSR1));
		_exit(1);
	}

	siginfo_t info = { 0 };

	TEST_RES(waitid(P_PID, pid, &info, WSTOPPED | WNOWAIT),
		 _ret == 0 && info.si_code == CLD_TRAPPED &&
			 info.si_status == SIGUSR1);
	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGUSR1);
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 1);
}
END_TEST()

FN_TEST(ptrace_multiple_tracees)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	const int TRACEE_COUNT = 8;
	pid_t pids[8];
	for (int i = 0; i < TRACEE_COUNT; i++) {
		pids[i] = TEST_SUCC(fork());
		if (pids[i] == 0) {
			CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
			CHECK(raise(SIGTERM));
			_exit(0);
		}
	}

	int stop_count = 0;
	while (stop_count < TRACEE_COUNT) {
		int status;
		pid_t waited = TEST_RES(waitpid(0, &status, 0),
					WIFSTOPPED(status) &&
						WSTOPSIG(status) == SIGTERM);
		int found = 0;
		for (int i = 0; i < TRACEE_COUNT; i++) {
			if (waited == pids[i]) {
				found = 1;
				break;
			}
		}
		TEST_RES(found, _ret == 1);
		stop_count++;
	}

	for (int i = 0; i < TRACEE_COUNT; i++) {
		TEST_SUCC(ptrace(PTRACE_CONT, pids[i], 0, 0));
	}

	int exit_count = 0;
	while (exit_count < TRACEE_COUNT) {
		int status;
		pid_t waited =
			TEST_RES(waitpid(0, &status, 0),
				 WIFEXITED(status) && WEXITSTATUS(status) == 0);
		int found = 0;
		for (int i = 0; i < TRACEE_COUNT; i++) {
			if (waited == pids[i]) {
				found = 1;
				break;
			}
		}
		TEST_RES(found, _ret == 1);
		exit_count++;
	}
}
END_TEST()

FN_TEST(ptrace_kill_from_signal_stop)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int *flag = TEST_SUCC(mmap(NULL, 4096, PROT_READ | PROT_WRITE,
				   MAP_SHARED | MAP_ANONYMOUS, -1, 0));

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		// Trigger a page fault first.
		*flag = 1;
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGTERM));
		// This write is unreachable, because the child is in a ptrace-stop,
		// and the parent has sent a `SIGKILL` to it.
		*flag = 2;
		_exit(-1);
	}

	int status;
	siginfo_t si;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGTERM);
	TEST_RES(ptrace(PTRACE_GETSIGINFO, pid, 0, &si),
		 _ret == 0 && si.si_signo == SIGTERM);

	TEST_SUCC(ptrace(PTRACE_KILL, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFSIGNALED(status) &&
			 WTERMSIG(status) == SIGKILL && *flag == 1);
	TEST_SUCC(munmap((void *)flag, 4096));
}
END_TEST()

FN_TEST(ptrace_syscall_stop_wait_continue)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGSTOP));
		CHECK(syscall(SYS_getppid));
		_exit(0);
	}

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_SUCC(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACESYSGOOD));

	TEST_SUCC(ptrace(PTRACE_SYSCALL, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFSTOPPED(status) &&
			 WSTOPSIG(status) == (SIGTRAP | 0x80));

	TEST_SUCC(ptrace(PTRACE_SYSCALL, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFSTOPPED(status) &&
			 WSTOPSIG(status) == (SIGTRAP | 0x80));

	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_peek_poke_data)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int pipefd[2];
	TEST_SUCC(pipe(pipefd));

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		CHECK(close(pipefd[0]));

		unsigned long *word =
			CHECK_WITH(mmap(NULL, 4096, PROT_READ | PROT_WRITE,
					MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
				   _ret != MAP_FAILED);
		*word = 0x0123456789abcdefUL;

		unsigned long addr = (unsigned long)word;
		CHECK(write(pipefd[1], &addr, sizeof(addr)));
		CHECK(close(pipefd[1]));

		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGSTOP));

		if (*word != 0x0fedcba987654321UL) {
			CHECK(munmap(word, 4096));
			_exit(1);
		}
		CHECK(munmap(word, 4096));
		_exit(0);
	}

	TEST_SUCC(close(pipefd[1]));

	unsigned long addr = 0;
	TEST_RES(read(pipefd[0], &addr, sizeof(addr)), _ret == sizeof(addr));
	TEST_SUCC(close(pipefd[0]));

	int status = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);

	char mempath[64];
	TEST_RES(snprintf(mempath, sizeof(mempath), "/proc/%d/mem", pid),
		 _ret > 0 && _ret < (int)sizeof(mempath));
	int proc_mem_fd = TEST_SUCC(open(mempath, O_RDWR));

	unsigned long proc_word = read_proc_mem_word(proc_mem_fd, addr);

	TEST_RES(ptrace(PTRACE_PEEKDATA, pid, (void *)addr, 0),
		 _ret == proc_word);
	TEST_RES(ptrace(PTRACE_PEEKTEXT, pid, (void *)addr, 0),
		 _ret == proc_word);

	unsigned long new_value = 0x0fedcba987654321UL;
	TEST_SUCC(ptrace(PTRACE_POKEDATA, pid, (void *)addr, new_value));
	TEST_RES(read_proc_mem_word(proc_mem_fd, addr), _ret == new_value);
	TEST_SUCC(ptrace(PTRACE_POKETEXT, pid, (void *)addr, new_value));
	TEST_RES(read_proc_mem_word(proc_mem_fd, addr), _ret == new_value);

	TEST_SUCC(close(proc_mem_fd));
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()

FN_TEST(ptrace_traceme_without_cap_sys_ptrace)
{
	int old_scope = read_yama_scope();
	SKIP_TEST_IF(old_scope == YAMA_SCOPE_NO_ATTACH);

	// Ensure Yama relational mode is active so that a tracer without
	// `CAP_SYS_PTRACE` exercises the ancestor check during `PTRACE_TRACEME`.
	if (old_scope != YAMA_SCOPE_RELATIONAL) {
		write_yama_scope(YAMA_SCOPE_RELATIONAL);
	}

	pid_t tracer = TEST_SUCC(fork());
	if (tracer == 0) {
		drop_capability(CAP_SYS_PTRACE);

		pid_t tracee = CHECK(fork());
		if (tracee == 0) {
			CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
			CHECK(raise(SIGSTOP));
			_exit(0);
		}

		int status = 0;
		CHECK_WITH(waitpid(tracee, &status, 0),
			   _ret == tracee && WIFSTOPPED(status) &&
				   WSTOPSIG(status) == SIGSTOP);
		CHECK(ptrace(PTRACE_CONT, tracee, 0, 0));
		CHECK_WITH(waitpid(tracee, &status, 0),
			   _ret == tracee && WIFEXITED(status) &&
				   WEXITSTATUS(status) == 0);
		_exit(0);
	}

	int status = 0;
	pid_t waited = waitpid(tracer, &status, 0);
	if (old_scope != YAMA_SCOPE_RELATIONAL) {
		write_yama_scope(old_scope);
	}
	TEST_RES(waited, _ret == tracer && WIFEXITED(status) &&
				 WEXITSTATUS(status) == 0);
}
END_TEST()
