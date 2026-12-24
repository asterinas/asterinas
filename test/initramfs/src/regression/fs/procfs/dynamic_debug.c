// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define CONTROL "/proc/dynamic_debug/control"

static unsigned site_id;
static char site_module[512];

// Save the first parseable site's ID and module for later tests.
static int find_debug_site(void)
{
	FILE *file = fopen(CONTROL, "r");
	if (!file)
		return -1;

	char *line = NULL;
	size_t capacity = 0;
	char path[512], state[9];
	int found = 0;
	while (getline(&line, &capacity, file) != -1) {
		if (sscanf(line, "%u %511s %511s %8s", &site_id, path,
			   site_module, state) == 4) {
			found = 1;
			break;
		}
	}
	free(line);
	if (fclose(file) != 0)
		return -1;
	if (!found) {
		errno = ENOENT;
		return -1;
	}
	return 0;
}

static int expect_state(unsigned id, const char *expected)
{
	FILE *file = fopen(CONTROL, "r");
	if (!file)
		return -1;
	char *line = NULL;
	size_t capacity = 0;
	unsigned found;
	char state[9];
	int matched = 0;
	while (getline(&line, &capacity, file) != -1) {
		if (sscanf(line, "%u %*s %*s %8s", &found, state) == 2 &&
		    found == id) {
			matched = strcmp(state, expected) == 0;
			break;
		}
	}
	free(line);
	if (fclose(file) != 0)
		return -1;
	if (!matched) {
		errno = EIO;
		return -1;
	}
	return 0;
}

static int write_command(const char *command)
{
	int fd = open(CONTROL, O_WRONLY);
	if (fd < 0)
		return -1;
	size_t len = strlen(command);
	ssize_t written = write(fd, command, len);
	int saved_errno = errno;
	int close_result = close(fd);
	if (written != (ssize_t)len) {
		errno = written < 0 ? saved_errno : EIO;
		return -1;
	}
	return close_result;
}

static int set_site_state(const char *action, const char *expected)
{
	char command[600];
	int len = snprintf(command, sizeof(command), "module %s %s",
			   site_module, action);
	if (len < 0 || (size_t)len >= sizeof(command)) {
		errno = EOVERFLOW;
		return -1;
	}
	if (write_command(command) < 0)
		return -1;
	return expect_state(site_id, expected);
}

FN_TEST(dynamic_debug_control_lists_sites)
{
	TEST_SUCC(find_debug_site());
}
END_TEST()

FN_TEST(dynamic_debug_control_supports_offset_reads)
{
	int fd = TEST_SUCC(open(CONTROL, O_RDONLY));
	char a[32], b[32];
	TEST_RES(read(fd, a, sizeof(a)), _ret == sizeof(a));
	TEST_RES(pread(fd, b, sizeof(b), 0), _ret == sizeof(b));
	TEST_RES(memcmp(a, b, sizeof(a)), _ret == 0);
	// A read starting in the middle of a row must skip exactly that prefix.
	TEST_RES(pread(fd, b, sizeof(b) - 1, 1), _ret == sizeof(b) - 1);
	TEST_RES(memcmp(a + 1, b, sizeof(b) - 1), _ret == 0);
	TEST_RES(pread(fd, b, sizeof(b), 1 << 30), _ret == 0);
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(dynamic_debug_control_changes_site_state)
{
	TEST_SUCC(find_debug_site());
	TEST_SUCC(set_site_state("=_", "=_"));
	TEST_SUCC(set_site_state("+p", "=p"));
	TEST_SUCC(set_site_state("-p", "=_"));
	TEST_SUCC(set_site_state("=p", "=p"));
	TEST_SUCC(set_site_state("=_", "=_"));
}
END_TEST()

FN_TEST(dynamic_debug_control_flags)
{
	TEST_SUCC(find_debug_site());
	TEST_SUCC(set_site_state("=dtlsfmp", "=pmfsltd"));
	TEST_SUCC(set_site_state("-m", "=pfsltd"));
	TEST_SUCC(set_site_state("-p", "=fsltd"));
	TEST_SUCC(set_site_state("+p", "=pfsltd"));
	TEST_SUCC(set_site_state("=_", "=_"));
}
END_TEST()

// Distinct invalid descriptors let test/check_dynamic_debug.py verify the
// actual console output, including the suppressed call.
FN_TEST(dynamic_debug_output)
{
	TEST_SUCC(write_command("file chdir.rs =p"));
	TEST_ERRNO(fchdir(98101), EBADF);
	TEST_SUCC(write_command("file chdir.rs +m"));
	TEST_ERRNO(fchdir(98102), EBADF);
	TEST_SUCC(write_command("file chdir.rs +fsl"));
	TEST_ERRNO(fchdir(98103), EBADF);
	TEST_SUCC(write_command("file chdir.rs -mp"));
	TEST_ERRNO(fchdir(98104), EBADF);
	TEST_SUCC(write_command("file chdir.rs +p"));
	TEST_ERRNO(fchdir(98105), EBADF);
	TEST_SUCC(write_command("file chdir.rs =ptd"));
	TEST_ERRNO(fchdir(98106), EBADF);
	TEST_SUCC(write_command("file chdir.rs =p"));
	TEST_ERRNO(fchdir(98107), EBADF);
	TEST_SUCC(write_command("file chdir.rs =_"));
}
END_TEST()

FN_TEST(dynamic_debug_control_intersects_selectors)
{
	TEST_SUCC(find_debug_site());
	TEST_SUCC(set_site_state("+p", "=p"));
	TEST_SUCC(write_command("module * file no_such_file.rs -p"));
	TEST_SUCC(expect_state(site_id, "=p"));
	TEST_ERRNO(write_command("invalid;file * module * -p"), EINVAL);
	TEST_SUCC(expect_state(site_id, "=_"));
	TEST_SUCC(write_command("=_"));
}
END_TEST()

static int count_sites_in_state(const char *expected)
{
	FILE *file = fopen(CONTROL, "r");
	if (!file)
		return -1;

	char *line = NULL;
	size_t capacity = 0;
	int count = 0;
	while (getline(&line, &capacity, file) != -1) {
		char state[9];
		if (sscanf(line, "%*u %*s %*s %8s", state) != 1 ||
		    strcmp(state, expected) != 0)
			break;
		count++;
	}
	int complete = feof(file) && !ferror(file);
	free(line);
	if (fclose(file) != 0 || !complete || !count)
		return -1;
	return count;
}

FN_TEST(dynamic_debug_control_switches_all_sites)
{
	TEST_SUCC(write_command("-p\n"));
	int count = TEST_RES(count_sites_in_state("=_"), _ret > 0);
	TEST_SUCC(write_command("+p\n"));
	int enabled = count_sites_in_state("=p");
	// Disable verbose logging before reporting any mismatch.
	TEST_SUCC(write_command("-p\n"));
	TEST_RES(enabled, _ret == count);
	TEST_RES(count_sites_in_state("=_"), _ret == count);
}
END_TEST()

FN_TEST(dynamic_debug_control_rejects_malformed_command)
{
	int fd = TEST_SUCC(open(CONTROL, O_WRONLY));
	TEST_ERRNO(write(fd, "bogus x +p", 10), EINVAL);
	TEST_ERRNO(write(fd, "line 1 +z", 9), EINVAL);
	TEST_ERRNO(write_command("+px"), EINVAL);
	TEST_ERRNO(write_command("line 0 +p"), EINVAL);
	TEST_ERRNO(write_command("file a file b +p"), EINVAL);
	TEST_ERRNO(write_command("module a module b +p"), EINVAL);
	TEST_ERRNO(write_command("line 1 line 2 +p"), EINVAL);
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(dynamic_debug_control_rejects_oversized_command)
{
	int fd = TEST_SUCC(open(CONTROL, O_WRONLY));
	char too_long[4096];
	memset(too_long, 'x', sizeof(too_long));
	TEST_ERRNO(write(fd, too_long, sizeof(too_long)), E2BIG);
	TEST_SUCC(close(fd));
}
END_TEST()

// A process running as an unprivileged UID must not write the control file.
FN_TEST(dynamic_debug_control_restricts_unprivileged_writes)
{
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		if (setuid(65534) != 0)
			_exit(1);
		int fd = open(CONTROL, O_WRONLY);
		if (fd >= 0) {
			errno = 0;
			ssize_t result = write(fd, "line 1 +p", 9);
			int saved_errno = errno;
			close(fd);
			_exit(result == -1 && saved_errno == EPERM ? 0 : 1);
		}
		_exit(errno == EACCES || errno == EPERM ? 0 : 1);
	}
	int status;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
}
END_TEST()
