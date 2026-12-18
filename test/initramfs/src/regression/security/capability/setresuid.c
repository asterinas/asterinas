// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

/* (uid_t)-2 and (uid_t)-100 */
#define NON_SENTINEL_UID 0xfffffffeL
#define ANOTHER_NON_SENTINEL_UID 0xffffff9cL

static int probe_non_sentinel_uid(long ruid, long euid, long suid)
{
	uid_t before_r, before_e, before_s;
	uid_t r, e, s;
	long ret;
	int err;
	pid_t pid;
	int status;

	pid = fork();
	if (pid < 0)
		return 2;

	if (pid == 0) {
		if (geteuid() == 0) {
			if (setgid(1000) != 0 || setuid(1000) != 0)
				_exit(2);
		}
		if (syscall(SYS_getresuid, &before_r, &before_e,
			    &before_s) < 0)
			_exit(2);

		errno = 0;
		ret = syscall(SYS_setresuid, ruid, euid, suid);
		err = errno;

		if (syscall(SYS_getresuid, &r, &e, &s) < 0)
			_exit(2);

		if (ret == 0)
			_exit(1);

		if (r != before_r || e != before_e || s != before_s)
			_exit(2);
		if (err == EINVAL || err == EPERM)
			_exit(0);
		_exit(2);
	}

	if (waitpid(pid, &status, 0) < 0)
		return 2;
	if (!WIFEXITED(status))
		return 2;
	return WEXITSTATUS(status);
}

FN_TEST(setresuid_rejects_non_sentinel_negative_uid)
{
	uid_t r0, e0, s0, r1, e1, s1;

	TEST_SUCC(syscall(SYS_getresuid, &r0, &e0, &s0));
	TEST_SUCC(syscall(SYS_setresuid, (long)-1, (long)-1, (long)-1));
	TEST_SUCC(syscall(SYS_getresuid, &r1, &e1, &s1));
	TEST_RES((int)(r1 == r0 && e1 == e0 && s1 == s0), _ret == 1);

	TEST_RES(probe_non_sentinel_uid(NON_SENTINEL_UID, -1L, -1L), _ret == 0);
	TEST_RES(probe_non_sentinel_uid(-1L, NON_SENTINEL_UID, -1L), _ret == 0);
	TEST_RES(probe_non_sentinel_uid(-1L, -1L, NON_SENTINEL_UID), _ret == 0);
	TEST_RES(probe_non_sentinel_uid(ANOTHER_NON_SENTINEL_UID, -1L, -1L),
		 _ret == 0);
}
END_TEST()
