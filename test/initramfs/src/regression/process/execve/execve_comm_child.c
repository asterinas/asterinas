// SPDX-License-Identifier: MPL-2.0

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../../common/test.h"

#define EXPECTED_COMM_ENV "EXPECTED_COMM"

static int check_proc_comm(const char *expected_comm)
{
	char expected_comm_with_newline[64];
	char comm[64];
	FILE *file;

	snprintf(expected_comm_with_newline, sizeof(expected_comm_with_newline),
		 "%s\n", expected_comm);

	file = ASSERT_RES(fopen("/proc/self/comm", "r"), _ret != NULL);
	ASSERT_RES(fgets(comm, sizeof(comm), file), _ret != NULL);
	ASSERT_RES(fclose(file), _ret == 0);

	return strcmp(comm, expected_comm_with_newline) != 0;
}

static int check_proc_stat(const char *expected_comm)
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

FN_TEST(exec_comm)
{
	const char *expected_comm =
		ASSERT_RES(getenv(EXPECTED_COMM_ENV), _ret != NULL);

	ASSERT_RES(check_proc_comm(expected_comm), _ret == 0);
	ASSERT_RES(check_proc_stat(expected_comm), _ret == 0);
}
