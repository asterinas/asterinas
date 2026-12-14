// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/by_subsystem/capability.h"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CAP_MASK(capability) (1ULL << (capability))

static void read_proc_capbnd(uint64_t *capbnd)
{
	FILE *status_file;
	char line[256];
	int found_capbnd = 0;

	status_file = ASSERT_RES(fopen("/proc/self/status", "r"), _ret != NULL);

	while (fgets(line, sizeof(line), status_file) != NULL) {
		unsigned long long value;

		if (sscanf(line, "CapBnd:\t%llx", &value) != 1) {
			continue;
		}

		*capbnd = (uint64_t)value;
		found_capbnd = 1;
		break;
	}

	ASSERT_SUCC(fclose(status_file));
	ASSERT_RES(found_capbnd, _ret == 1);
}

FN_TEST(read_initial_bounding_set)
{
	ASSERT_RES(prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN), _ret == 1);
}

FN_TEST(read_invalid_capability)
{
	ASSERT_ERRNO(prctl(PR_CAPBSET_READ, CAP_LAST_CAP + 1), EINVAL);
}

FN_TEST(drop_bounding_cap)
{
	pid_t pid;
	int status;

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		uint64_t initial_capbnd;
		uint64_t capbnd;
		struct __user_cap_data_struct cap_data[2] = {};

		// Test 1: `PR_CAPBSET_DROP` works.

		ASSERT_RES(prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN), _ret == 1);
		read_proc_capbnd(&initial_capbnd);

		ASSERT_SUCC(prctl(PR_CAPBSET_DROP, CAP_SYS_ADMIN));
		ASSERT_RES(prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN), _ret == 0);
		read_proc_capbnd(&capbnd);
		ASSERT_RES(capbnd,
			   _ret == (initial_capbnd & ~CAP_MASK(CAP_SYS_ADMIN)));

		// Test 2: New inheritable capabilities must be bounding capabilities.

		read_cap_data(cap_data);
		cap_data[0].inheritable &= ~(1U << CAP_SYS_ADMIN);
		write_cap_data(cap_data);

		cap_data[0].inheritable |= (1U << CAP_SYS_ADMIN);
		ASSERT_RES(__write_cap_data(cap_data),
			   _ret == -1 && errno == EPERM);

		_exit(EXIT_SUCCESS);
	}

	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_RES(prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN), _ret == 1);
}

FN_TEST(drop_bounding_cap_without_cap_setpcap)
{
	pid_t pid;
	int status;

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		struct __user_cap_data_struct cap_data[2] = {};

		read_cap_data(cap_data);
		cap_data[0].effective &= ~(1U << CAP_SETPCAP);
		write_cap_data(cap_data);

		ASSERT_RES(prctl(PR_CAPBSET_DROP, CAP_SYS_ADMIN),
			   _ret == -1 && errno == EPERM);
		ASSERT_RES(prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN), _ret == 1);

		_exit(EXIT_SUCCESS);
	}

	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
	ASSERT_RES(prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN), _ret == 1);
}
