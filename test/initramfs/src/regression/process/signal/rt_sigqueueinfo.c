// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <signal.h>
#include <stdint.h>
#include <sys/signalfd.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(sigqueue_signalfd_fields)
{
	sigset_t mask;
	sigemptyset(&mask);
	sigaddset(&mask, SIGUSR1);
	sigaddset(&mask, SIGUSR2);
	TEST_SUCC(sigprocmask(SIG_BLOCK, &mask, NULL));

	int sfd = TEST_SUCC(signalfd(-1, &mask, SFD_CLOEXEC | SFD_NONBLOCK));

	pid_t parent = getpid();
	uint32_t uid = getuid();
	uint64_t sigval_bits = 0x123456780000002aULL;
	struct signalfd_siginfo fdsi;

	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK(sigqueue(
			parent, SIGUSR1,
			(const union sigval){
				.sival_ptr = (void *)(uintptr_t)sigval_bits }));
		CHECK(kill(parent, SIGUSR2));
		_exit(0);
	}

	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);

	TEST_RES(read(sfd, &fdsi, sizeof(fdsi)),
		 _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1 &&
			 fdsi.ssi_code == SI_QUEUE &&
			 fdsi.ssi_pid == (uint32_t)child &&
			 fdsi.ssi_uid == uid && fdsi.ssi_int == 42 &&
			 fdsi.ssi_ptr == sigval_bits);

	TEST_RES(read(sfd, &fdsi, sizeof(fdsi)),
		 _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR2 &&
			 fdsi.ssi_code == SI_USER &&
			 fdsi.ssi_pid == (uint32_t)child &&
			 fdsi.ssi_uid == uid);

	siginfo_t info = { 0 };
	info.si_signo = SIGFPE;
	info.si_code = FPE_FLTSUB;
	info.si_pid = parent;
	info.si_uid = 1234;
	((uint8_t *)&info)[sizeof(info) - 1] = 1;
	TEST_ERRNO(syscall(SYS_rt_sigqueueinfo, gettid(), SIGUSR1, &info),
		   E2BIG);

	((uint8_t *)&info)[sizeof(info) - 1] = 0;
	TEST_SUCC(syscall(SYS_rt_sigqueueinfo, gettid(), SIGUSR1, &info));
	TEST_RES(read(sfd, &fdsi, sizeof(fdsi)),
		 _ret == sizeof(fdsi) && fdsi.ssi_signo == SIGUSR1 &&
			 fdsi.ssi_code == FPE_FLTSUB &&
			 fdsi.ssi_pid == (uint32_t)parent &&
			 fdsi.ssi_uid == 1234);

	TEST_SUCC(close(sfd));
}
END_TEST()
