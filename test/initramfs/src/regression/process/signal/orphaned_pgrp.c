// SPDX-License-Identifier: MPL-2.0

#include <signal.h>
#include <unistd.h>
#include <sys/prctl.h>
#include <sys/wait.h>

#include "../../common/test.h"

static volatile sig_atomic_t caught;

static void handle_signal(int sig)
{
	caught = sig;
}

// Return the first status, resuming and reaping even an unexpected stop.
static int wait_for_child(pid_t child)
{
	int status, final_status;

	child = CHECK(waitpid(child, &status, WUNTRACED));
	if (WIFSTOPPED(status)) {
		CHECK(kill(child, SIGCONT));
		CHECK_WITH(waitpid(child, &final_status, 0),
			   WIFEXITED(final_status) &&
				   WEXITSTATUS(final_status) == 0);
	}
	return status;
}

static int signal_orphaned_group(int sig, void (*handler)(int))
{
	pid_t child = CHECK(fork());
	if (child == 0) {
		// The only member's parent is in another session.
		CHECK(setsid());
		CHECK_WITH(signal(sig, handler), _ret != SIG_ERR);
		CHECK(kill(0, sig));
		_exit(handler == SIG_DFL || caught == sig ? 0 : 1);
	}
	return wait_for_child(child);
}

FN_SETUP(unblock_signals)
{
	sigset_t mask;
	CHECK(sigemptyset(&mask));
	CHECK(sigprocmask(SIG_SETMASK, &mask, NULL));
}
END_SETUP()

FN_TEST(orphaned_group)
{
	TEST_RES(signal_orphaned_group(SIGTSTP, SIG_DFL), _ret == 0);
	TEST_RES(signal_orphaned_group(SIGTTIN, SIG_DFL), _ret == 0);
	TEST_RES(signal_orphaned_group(SIGTTOU, SIG_DFL), _ret == 0);
	TEST_RES(signal_orphaned_group(SIGTTIN, handle_signal), _ret == 0);
}
END_TEST()

FN_TEST(unconditional_stop)
{
	pid_t child = CHECK(fork());
	if (child == 0) {
		CHECK(setsid());
		CHECK(kill(0, SIGSTOP));
		_exit(0);
	}
	TEST_RES(wait_for_child(child),
		 WIFSTOPPED(_ret) && WSTOPSIG(_ret) == SIGSTOP);
}
END_TEST()

FN_TEST(non_orphaned_group)
{
	// The grandchild's parent is in its group. Only the child's parent
	// is in another group in the same session.
	pid_t child = CHECK(fork());
	if (child == 0) {
		CHECK(setpgid(0, 0));
		pid_t grandchild = CHECK(fork());
		if (grandchild == 0) {
			CHECK_WITH(signal(SIGTTIN, SIG_DFL), _ret != SIG_ERR);
			CHECK(kill(getpid(), SIGTTIN));
			_exit(0);
		}
		int status = wait_for_child(grandchild);
		if (!WIFSTOPPED(status) || WSTOPSIG(status) != SIGTTIN)
			_exit(1);
		_exit(0);
	}
	TEST_RES(wait_for_child(child), _ret == 0);
}
END_TEST()

FN_TEST(orphaned_after_parent_exit)
{
	int gate[2];
	CHECK(prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0));
	CHECK(pipe(gate));

	pid_t child = CHECK(fork());
	if (child == 0) {
		CHECK(setsid());
		pid_t grandchild = CHECK(fork());
		if (grandchild != 0) {
			CHECK(setpgid(grandchild, grandchild));
			_exit(0);
		}

		// Wait for the subreaper in the original session to adopt us.
		char byte;
		CHECK(close(gate[1]));
		CHECK_WITH(read(gate[0], &byte, 1), _ret == 0);
		CHECK_WITH(signal(SIGTTIN, SIG_DFL), _ret != SIG_ERR);
		CHECK(kill(0, SIGTTIN));
		_exit(0);
	}

	CHECK(close(gate[0]));
	CHECK_WITH(wait_for_child(child), _ret == 0);
	CHECK(close(gate[1]));
	TEST_RES(wait_for_child(-1), _ret == 0);
}
END_TEST()

FN_TEST(stop_during_reparenting)
{
	// The group stays attached throughout adoption. Before the parent
	// exits it links the group to us. Afterwards we parent the grandchild.
	CHECK(prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0));
	pid_t child = CHECK(fork());
	if (child == 0) {
		CHECK(setpgid(0, 0));
		if (CHECK(fork()) != 0)
			_exit(0);

		CHECK_WITH(signal(SIGTTIN, SIG_DFL), _ret != SIG_ERR);
		CHECK(kill(getpid(), SIGTTIN));
		_exit(0);
	}

	CHECK_WITH(wait_for_child(child), _ret == 0);
	TEST_RES(wait_for_child(-1),
		 WIFSTOPPED(_ret) && WSTOPSIG(_ret) == SIGTTIN);
}
END_TEST()
