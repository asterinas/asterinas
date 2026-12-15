/* SPDX-License-Identifier: MPL-2.0 */

#ifndef LSM_CMDLINE_H
#define LSM_CMDLINE_H

#include <ctype.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#include "test.h"

#define CMDLINE_BUFFER_SIZE 4096

static inline __attribute__((unused)) char *trim_whitespace(char *string)
{
	char *end;

	while (isspace((unsigned char)*string)) {
		string++;
	}

	end = string + strlen(string);
	while (end > string && isspace((unsigned char)*(end - 1))) {
		end--;
	}
	*end = '\0';

	return string;
}

/* Non-repeatable kernel parameters use the value from their last occurrence. */
static inline __attribute__((unused)) bool
find_last_cmdline_param(const char *prefix, char value[CMDLINE_BUFFER_SIZE])
{
	char cmdline[CMDLINE_BUFFER_SIZE];
	bool found = false;
	size_t prefix_len = strlen(prefix);
	int fd = CHECK(open("/proc/cmdline", O_RDONLY));
	ssize_t len = CHECK(read(fd, cmdline, CMDLINE_BUFFER_SIZE - 1));

	cmdline[len] = '\0';
	CHECK(close(fd));

	// Like the kernel, keep quoted whitespace and stop before init arguments.
	for (char *cursor = cmdline; *cursor;) {
		char *token = cursor;
		bool quoted = false;

		while (*cursor &&
		       (quoted || !isspace((unsigned char)*cursor))) {
			if (*cursor == '"') {
				quoted = !quoted;
			}
			cursor++;
		}
		if (*cursor) {
			*cursor++ = '\0';
		}

		if (strcmp(token, "--") == 0) {
			break;
		}

		if (strncmp(token, prefix, prefix_len) != 0) {
			continue;
		}
		CHECK_WITH(snprintf(value, CMDLINE_BUFFER_SIZE, "%s",
				    token + prefix_len),
			   _ret >= 0 && _ret < CMDLINE_BUFFER_SIZE);
		found = true;
	}

	return found;
}

static inline __attribute__((unused)) bool
lsm_list_contains(const char *list, const char *module_name)
{
	char list_copy[CMDLINE_BUFFER_SIZE];
	char *saveptr = NULL;

	CHECK_WITH(snprintf(list_copy, sizeof(list_copy), "%s", list),
		   _ret >= 0 && _ret < (int)sizeof(list_copy));
	for (char *module = strtok_r(list_copy, ",", &saveptr); module;
	     module = strtok_r(NULL, ",", &saveptr)) {
		if (strcmp(trim_whitespace(module), module_name) == 0) {
			return true;
		}
	}

	return false;
}

#endif
