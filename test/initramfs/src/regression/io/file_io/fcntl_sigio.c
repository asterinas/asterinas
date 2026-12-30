// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <signal.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

static sigset_t sigio_set;

FN_BEFORE_ALL(init)
{
	ASSERT(getuid() == 0);
	ASSERT(geteuid() == 0);
	ASSERT_SUCC(sigemptyset(&sigio_set));
	ASSERT_SUCC(sigaddset(&sigio_set, SIGIO));
}

FN_TEST(sigio_permissions)
{
	const struct {
		const char *name;
		uid_t sender_ruid, sender_euid;
		uid_t target_ruid, target_euid, target_suid;
		int expected_signal;
	} cases[] = {
		{ "root sender", 0, 0, 2000, 2000, 2000, SIGIO },
		{ "unrelated UIDs", 1000, 1001, 2000, 2000, 2000, -1 },
		{ "real matches real", 1000, 1001, 1000, 2000, 2000, SIGIO },
		{ "real matches saved", 1000, 1001, 2000, 2000, 1000, SIGIO },
		{ "effective matches real", 1000, 1001, 1001, 2000, 2000,
		  SIGIO },
		{ "effective matches saved", 1000, 1001, 2000, 2000, 1001,
		  SIGIO },
		{ "target effective UID is insufficient", 1000, 1001, 2000,
		  1001, 2000, -1 },
		{ "target changes identity after F_SETOWN", 0, 1001, 2000, 2000,
		  2000, -1 },
	};

	for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
		printf("SIGIO permission case: %s\n", cases[i].name);
		int io[2], proceed[2], ready[2];
		char byte;
		ASSERT_SUCC(pipe(io));
		ASSERT_SUCC(pipe(proceed));
		ASSERT_SUCC(pipe(ready));

		// Each case has its own recipient, so queued signals cannot leak between cases.
		pid_t pid = ASSERT_SUCC(fork());
		if (pid == 0) {
			ASSERT_SUCC(close(io[1]));
			ASSERT_SUCC(close(proceed[1]));
			ASSERT_SUCC(close(ready[0]));
			ASSERT_SUCC(sigprocmask(SIG_BLOCK, &sigio_set, NULL));
			ASSERT_RES(read(proceed[0], &byte, 1),
				   _ret == 1 && byte == 'p');

			// Change the target's credentials only after its owner has been set.
			ASSERT_SUCC(setresuid(cases[i].target_ruid,
					      cases[i].target_euid,
					      cases[i].target_suid));
			ASSERT_RES(write(ready[1], "r", 1), _ret == 1);
			ASSERT_RES(read(io[0], &byte, 1),
				   _ret == 1 && byte == 'i');

			struct timespec timeout = { .tv_sec = 1 };
			if (cases[i].expected_signal == -1) {
				ASSERT_ERRNO(sigtimedwait(&sigio_set, NULL,
							  &timeout),
					     EAGAIN);
			} else {
				ASSERT_RES(sigtimedwait(&sigio_set, NULL,
							&timeout),
					   _ret == cases[i].expected_signal);
			}

			ASSERT_SUCC(close(io[0]));
			ASSERT_SUCC(close(proceed[0]));
			ASSERT_SUCC(close(ready[1]));
			_exit(EXIT_SUCCESS);
		}

		ASSERT_SUCC(close(proceed[0]));
		ASSERT_SUCC(close(ready[1]));

		// Replacing the same owner must refresh the saved credentials.
		ASSERT_SUCC(fcntl(io[0], F_SETOWN, pid));
		ASSERT_SUCC(setresuid(cases[i].sender_ruid,
				      cases[i].sender_euid, 0));
		ASSERT_SUCC(fcntl(io[0], F_SETOWN, pid));
		ASSERT_RES(syscall(SYS_fcntl, io[0], F_GETOWN, 0), _ret == pid);

		// Restoring root must not grant permission to a previously unprivileged owner.
		ASSERT_SUCC(setresuid(0, 0, 0));
		ASSERT_RES(write(proceed[1], "p", 1), _ret == 1);
		ASSERT_RES(read(ready[0], &byte, 1), _ret == 1 && byte == 'r');

		int flags = ASSERT_SUCC(fcntl(io[0], F_GETFL));
		ASSERT_SUCC(fcntl(io[0], F_SETFL, flags | O_ASYNC));
		// Re-registering the observer must also preserve the original credentials.
		ASSERT_SUCC(fcntl(io[0], F_SETFL, flags));
		ASSERT_SUCC(fcntl(io[0], F_SETFL, flags | O_ASYNC));
		ASSERT_RES(write(io[1], "i", 1), _ret == 1);

		int status;
		ASSERT_RES(waitpid(pid, &status, 0),
			   _ret == pid && WIFEXITED(status) &&
				   WEXITSTATUS(status) == EXIT_SUCCESS);

		ASSERT_SUCC(close(io[0]));
		ASSERT_SUCC(close(io[1]));
		ASSERT_SUCC(close(proceed[1]));
		ASSERT_SUCC(close(ready[0]));
	}
}
