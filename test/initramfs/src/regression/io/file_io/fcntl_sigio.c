// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <signal.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

static sigset_t sigio_set;

FN_SETUP(init)
{
	CHECK_WITH(getuid(), _ret == 0);
	CHECK_WITH(geteuid(), _ret == 0);
	CHECK(sigemptyset(&sigio_set));
	CHECK(sigaddset(&sigio_set, SIGIO));
}
END_SETUP()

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
		TEST_SUCC(pipe(io));
		TEST_SUCC(pipe(proceed));
		TEST_SUCC(pipe(ready));

		// Each case has its own recipient, so queued signals cannot leak between cases.
		pid_t pid = TEST_SUCC(fork());
		if (pid == 0) {
			CHECK(close(io[1]));
			CHECK(close(proceed[1]));
			CHECK(close(ready[0]));
			CHECK(sigprocmask(SIG_BLOCK, &sigio_set, NULL));
			CHECK_WITH(read(proceed[0], &byte, 1),
				   _ret == 1 && byte == 'p');

			// Change the target's credentials only after its owner has been set.
			CHECK(setresuid(cases[i].target_ruid,
					cases[i].target_euid,
					cases[i].target_suid));
			CHECK_WITH(write(ready[1], "r", 1), _ret == 1);
			CHECK_WITH(read(io[0], &byte, 1),
				   _ret == 1 && byte == 'i');

			struct timespec timeout = { .tv_sec = 1 };
			CHECK_WITH(sigtimedwait(&sigio_set, NULL, &timeout),
				   _ret == cases[i].expected_signal &&
					   (_ret == SIGIO || errno == EAGAIN));

			CHECK(close(io[0]));
			CHECK(close(proceed[0]));
			CHECK(close(ready[1]));
			_exit(EXIT_SUCCESS);
		}

		TEST_SUCC(close(proceed[0]));
		TEST_SUCC(close(ready[1]));

		// Replacing the same owner must refresh the saved credentials.
		TEST_SUCC(fcntl(io[0], F_SETOWN, pid));
		TEST_SUCC(setresuid(cases[i].sender_ruid, cases[i].sender_euid,
				    0));
		TEST_SUCC(fcntl(io[0], F_SETOWN, pid));
		TEST_RES(syscall(SYS_fcntl, io[0], F_GETOWN, 0), _ret == pid);

		// Restoring root must not grant permission to a previously unprivileged owner.
		TEST_SUCC(setresuid(0, 0, 0));
		TEST_RES(write(proceed[1], "p", 1), _ret == 1);
		TEST_RES(read(ready[0], &byte, 1), _ret == 1 && byte == 'r');

		int flags = TEST_SUCC(fcntl(io[0], F_GETFL));
		TEST_SUCC(fcntl(io[0], F_SETFL, flags | O_ASYNC));
		// Re-registering the observer must also preserve the original credentials.
		TEST_SUCC(fcntl(io[0], F_SETFL, flags));
		TEST_SUCC(fcntl(io[0], F_SETFL, flags | O_ASYNC));
		TEST_RES(write(io[1], "i", 1), _ret == 1);

		int status;
		TEST_RES(waitpid(pid, &status, 0),
			 _ret == pid && WIFEXITED(status) &&
				 WEXITSTATUS(status) == EXIT_SUCCESS);

		TEST_SUCC(close(io[0]));
		TEST_SUCC(close(io[1]));
		TEST_SUCC(close(proceed[1]));
		TEST_SUCC(close(ready[0]));
	}
}
END_TEST()
