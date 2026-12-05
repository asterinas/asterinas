// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <signal.h>
#include <stdint.h>
#include <sys/signalfd.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(sigqueue_signalfd_fields)
{
	sigset_t mask;
	sigemptyset(&mask);
	sigaddset(&mask, SIGUSR1);
	TEST_SUCC(sigprocmask(SIG_BLOCK, &mask, NULL));

	int sfd = TEST_SUCC(signalfd(-1, &mask, SFD_CLOEXEC | SFD_NONBLOCK));

	pid_t pid = getpid();
	uint32_t uid = getuid();
	struct signalfd_siginfo fdsi;

	TEST_SUCC(sigqueue(pid, SIGUSR1,
			   (const union sigval){ .sival_int = 42 }));
	TEST_RES(read(sfd, &fdsi, sizeof(fdsi)),
		 _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1 &&
			 fdsi.ssi_code == SI_QUEUE &&
			 fdsi.ssi_pid == (uint32_t)pid && fdsi.ssi_uid == uid &&
			 fdsi.ssi_int == 42);

	TEST_SUCC(kill(pid, SIGUSR1));
	TEST_RES(read(sfd, &fdsi, sizeof(fdsi)),
		 _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1 &&
			 fdsi.ssi_code == SI_USER &&
			 fdsi.ssi_pid == (uint32_t)pid && fdsi.ssi_uid == uid);

	TEST_SUCC(close(sfd));
}
END_TEST()
