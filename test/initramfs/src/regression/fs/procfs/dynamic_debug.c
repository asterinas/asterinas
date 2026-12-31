// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../../common/test.h"

static const char *control_path = "/proc/sys/kernel/dynamic_debug";

static ssize_t command(const char *text)
{
	int fd = CHECK(open(control_path, O_WRONLY));
	ssize_t written = write(fd, text, strlen(text));
	int saved_errno = errno;
	CHECK(close(fd));
	errno = saved_errno;
	return written;
}

static char *snapshot(void)
{
	size_t capacity = 1024 * 1024;
	char *data = malloc(capacity);
	CHECK_WITH(data, _ret != NULL);
	int fd = CHECK(open(control_path, O_RDONLY));
	size_t used = 0;
	ssize_t count;
	while ((count = CHECK(read(fd, data + used, capacity - used - 1))) !=
	       0) {
		used += count;
		CHECK_WITH(used, _ret < capacity - 1);
	}
	data[used] = 0;
	CHECK(close(fd));
	return data;
}

static int snapshot_sites_match(const char *data, const char *state)
{
	int site_count = 0;
	const char *line = data;

	while (*line != '\0') {
		const char *end = strchr(line, '\n');
		size_t length = end ? (size_t)(end - line) : strlen(line);

		if (strncmp(line, "rule ", 5) != 0) {
			if (length < 3 || line[length - 3] != ' ' ||
			    line[length - 2] != state[0] ||
			    line[length - 1] != state[1])
				return 0;
			site_count++;
		}
		line = end ? end + 1 : line + length;
	}

	return site_count > 0;
}

FN_TEST(dynamic_debug_transactions)
{
	int fd = open(control_path, O_RDWR);
	SKIP_TEST_IF(fd < 0);
	CHECK(close(fd));
	char *initial = snapshot();
	// Preserve an existing interactive debug session.
	if (strncmp(initial, "rule ", 5) == 0) {
		free(initial);
		SKIP_TEST_IF(1);
	}
	free(initial);

	ssize_t available = command("clear");
	SKIP_TEST_IF(available < 0 && errno == EOPNOTSUPP);
	TEST_RES(available, _ret == 5);
	TEST_SUCC(command("file \"*\" +p"));
	char *enabled = snapshot();
	TEST_RES(snapshot_sites_match(enabled, "+p"), _ret != 0);
	free(enabled);

	TEST_SUCC(command("file \"*\" -p"));
	char *disabled = snapshot();
	TEST_RES(snapshot_sites_match(disabled, "-p"), _ret != 0);

	TEST_ERRNO(command("clear; invalid syntax"), EINVAL);
	TEST_ERRNO(command("clear; file * +p"), EINVAL);
	TEST_ERRNO(command("clear; module aster_core* +p"), EINVAL);
	TEST_ERRNO(command("clear; func plain::function +p"), EINVAL);
	TEST_ERRNO(command("clear; line 8-12 +p"), EINVAL);
	char *unchanged = snapshot();
	TEST_RES(strcmp(disabled, unchanged), _ret == 0);
	free(disabled);
	free(unchanged);

	TEST_SUCC(command("clear"));
	TEST_ERRNO(command("delete 18446744073709551615"), ENOENT);
	TEST_ERRNO(command("line \"9-2\" +p"), EINVAL);
	TEST_ERRNO(command("file \"a\" file \"b\" +p"), EINVAL);
	char *cleared = snapshot();
	TEST_RES(strncmp(cleared, "rule ", 5), _ret != 0);
	free(cleared);
}
END_TEST()
