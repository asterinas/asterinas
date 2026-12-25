// SPDX-License-Identifier: MPL-2.0

#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define THREAD_NAME "fork_comm"

static int check_proc_stat_comm(const char *expected_comm)
{
	char expected_prefix[64];
	char stat[128];
	FILE *file;
	int pid;

	file = ASSERT_RES(fopen("/proc/self/stat", "r"), _ret != NULL);
	ASSERT_RES(fgets(stat, sizeof(stat), file), _ret != NULL);
	ASSERT_RES(fclose(file), _ret == 0);

	pid = getpid();
	snprintf(expected_prefix, sizeof(expected_prefix), "%d (%s) ", pid,
		 expected_comm);

	return strncmp(stat, expected_prefix, strlen(expected_prefix)) != 0;
}

FN_TEST(fork_inherits_thread_name)
{
	int status;
	pid_t pid;

	ASSERT_SUCC(prctl(PR_SET_NAME, THREAD_NAME));

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		ASSERT_RES(check_proc_stat_comm(THREAD_NAME), _ret == 0);
		_exit(0);
	}

	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
}

#define NEW_NAME "new_comm"
#define PAGE_SIZE 4096
#define TASK_COMM_LEN 16

FN_TEST(set_name_near_unmapped_page)
{
	char *addr = (char *)ASSERT_SUCC(
		mmap(NULL, PAGE_SIZE * 2, PROT_READ | PROT_WRITE,
		     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));

	// Keep only the first page mapped.
	ASSERT_SUCC(munmap(addr + PAGE_SIZE, PAGE_SIZE));

	// Place the short name at the very end of the mapped page.
	char *name_addr = addr + PAGE_SIZE - sizeof(NEW_NAME);
	memcpy(name_addr, NEW_NAME, sizeof(NEW_NAME));

	ASSERT_SUCC(prctl(PR_SET_NAME, name_addr));

	char comm[TASK_COMM_LEN] = { 0 };
	ASSERT_SUCC(prctl(PR_GET_NAME, comm));
	ASSERT_RES(strcmp(comm, NEW_NAME), _ret == 0);

	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
}
