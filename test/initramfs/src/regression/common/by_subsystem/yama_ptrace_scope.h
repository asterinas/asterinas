/* SPDX-License-Identifier: MPL-2.0 */

#ifndef YAMA_PTRACE_SCOPE_H
#define YAMA_PTRACE_SCOPE_H

#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include "../test.h"

#define YAMA_SCOPE_DISABLED 0
#define YAMA_SCOPE_RELATIONAL 1
#define YAMA_SCOPE_CAPABILITY 2
#define YAMA_SCOPE_NO_ATTACH 3

static inline __attribute__((unused)) int read_yama_scope(void)
{
	int fd = ASSERT_SUCC(
		open("/proc/sys/kernel/yama/ptrace_scope", O_RDONLY));
	char buf[32] = { 0 };
	ssize_t nread = ASSERT_SUCC(read(fd, buf, sizeof(buf) - 1));
	ASSERT_SUCC(close(fd));
	buf[nread] = '\0';
	return atoi(buf);
}

static inline __attribute__((unused)) void write_yama_scope(int scope)
{
	int fd =
		ASSERT_SUCC(open("/proc/sys/kernel/yama/ptrace_scope", O_RDWR));
	char buf[32] = { 0 };
	int len = ASSERT_SUCC(snprintf(buf, sizeof(buf), "%d\n", scope));
	ASSERT_SUCC(write(fd, buf, len));
	ASSERT_SUCC(close(fd));
}

#endif
