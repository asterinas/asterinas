// SPDX-License-Identifier: MPL-2.0

#include <stdbool.h>
#include <stdint.h>
#include <unistd.h>
#include <sys/auxv.h>
#include <sys/syscall.h>
#include <linux/capability.h>

#include "../../common/test.h"

static uint64_t effective;
static uint64_t permitted;
static uint64_t inheritable;
static unsigned long secure_exec;
static bool has_expected_gids;
static gid_t expected_gid, expected_egid;

FN_BEFORE_ALL(parse_cmdline)
{
	FILE *fp;

	fp = ASSERT_RES(fopen("/proc/self/cmdline", "r"), _ret != NULL);

	while (ASSERT_RES(fgetc(fp), _ret != EOF) != '\0')
		;

	ASSERT_RES(fscanf(fp, "%lx%*c%lx%*c%lx%*c%lu", &effective, &permitted,
			  &inheritable, &secure_exec),
		   _ret == 4);
	ASSERT_RES(fgetc(fp), _ret == '\0');

	// Only the setgid cases pass explicit real and effective GIDs.
	int fields =
		ASSERT_RES(fscanf(fp, "%u%*c%u", &expected_gid, &expected_egid),
			   _ret == EOF || _ret == 0 || _ret == 2);
	has_expected_gids = fields == 2;

	ASSERT_SUCC(fclose(fp));
}

FN_TEST(check_caps)
{
	struct __user_cap_header_struct hdr;
	struct __user_cap_data_struct data[2];

	hdr.version = _LINUX_CAPABILITY_VERSION_3;
	hdr.pid = 0;

	ASSERT_SUCC(syscall(SYS_capget, &hdr, data));

	ASSERT_RES(data[0].effective | (((uint64_t)data[1].effective) << 32),
		   _ret == effective);
	ASSERT_RES(data[0].permitted | (((uint64_t)data[1].permitted) << 32),
		   _ret == permitted);
	ASSERT_RES(data[0].inheritable |
			   (((uint64_t)data[1].inheritable) << 32),
		   _ret == inheritable);
}

FN_TEST(check_auxv_credentials)
{
	ASSERT_RES(getauxval(AT_UID), _ret == getuid());
	ASSERT_RES(getauxval(AT_EUID), _ret == geteuid());
	ASSERT_RES(getauxval(AT_GID), _ret == getgid());
	ASSERT_RES(getauxval(AT_EGID), _ret == getegid());
	ASSERT_RES(getauxval(AT_SECURE), _ret == secure_exec);
	if (has_expected_gids) {
		ASSERT_RES(getgid(), _ret == expected_gid);
		ASSERT_RES(getegid(), _ret == expected_egid);
	}
}
