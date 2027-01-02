// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../common/test.h"

FN_TEST(waitid_validates_idtype_and_id)
{
	siginfo_t si;

	memset(&si, 0, sizeof(si));
	TEST(waitid(P_PID, (id_t)-1, &si, WEXITED), EINVAL, _ret == -1);
	TEST(waitid(P_PID, 0, &si, WEXITED), EINVAL, _ret == -1);
	TEST(waitid(P_PGID, (id_t)-1, &si, WEXITED), EINVAL, _ret == -1);
	TEST(waitid((idtype_t)99, 1, &si, WEXITED), EINVAL, _ret == -1);
	TEST(waitid(P_PID, (id_t)getpid(), &si, WEXITED), ECHILD, _ret == -1);
}
END_TEST()
