// SPDX-License-Identifier: MPL-2.0

#include <stdbool.h>
#include <stdint.h>
#include <unistd.h>
#include <sys/auxv.h>
#include <sys/syscall.h>
#include <linux/capability.h>

#include "../../common/assert.h"

static uint64_t effective;
static uint64_t permitted;
static uint64_t inheritable;
static unsigned long secure_exec;
static bool has_expected_gids;
static gid_t expected_gid, expected_egid;

static void parse_cmdline(void)
{
	FILE *fp;

	fp = fopen("/proc/self/cmdline", "r");
	ASSERT(fp != NULL);

	while (ASSERT_SUCC(fgetc(fp)) != '\0')
		;

	ASSERT_RES(fscanf(fp, "%lx%*c%lx%*c%lx%*c%lu", &effective, &permitted,
			  &inheritable, &secure_exec),
		   _ret == 4);
	ASSERT_RES(fgetc(fp), _ret == '\0');

	// Only the setgid cases pass explicit real and effective GIDs.
	int fields = fscanf(fp, "%u%*c%u", &expected_gid, &expected_egid);
	ASSERT(fields == EOF || fields == 0 || fields == 2);
	has_expected_gids = fields == 2;

	ASSERT_SUCC(fclose(fp));
}

static void check_caps(void)
{
	struct __user_cap_header_struct hdr;
	struct __user_cap_data_struct data[2];

	hdr.version = _LINUX_CAPABILITY_VERSION_3;
	hdr.pid = 0;

	ASSERT_SUCC(syscall(SYS_capget, &hdr, data));

	ASSERT((data[0].effective | (((uint64_t)data[1].effective) << 32)) ==
	       effective);
	ASSERT((data[0].permitted | (((uint64_t)data[1].permitted) << 32)) ==
	       permitted);
	ASSERT((data[0].inheritable |
		(((uint64_t)data[1].inheritable) << 32)) == inheritable);
}

/* `getauxval()` returns zero for both a missing entry and a zero value. */
static unsigned long read_auxval(unsigned long type)
{
	errno = 0;
	unsigned long value = getauxval(type);
	ASSERT(errno == 0);
	return value;
}

static void check_auxv_credentials(void)
{
	ASSERT(read_auxval(AT_UID) == getuid());
	ASSERT(read_auxval(AT_EUID) == geteuid());
	ASSERT(read_auxval(AT_GID) == getgid());
	ASSERT(read_auxval(AT_EGID) == getegid());
	ASSERT(read_auxval(AT_SECURE) == secure_exec);
	if (has_expected_gids) {
		ASSERT(getgid() == expected_gid);
		ASSERT(getegid() == expected_egid);
	}
}

// Check the credentials set by `execve()` in the process that called it.
int main(void)
{
	parse_cmdline();
	check_caps();
	check_auxv_credentials();
	return EXIT_SUCCESS;
}
