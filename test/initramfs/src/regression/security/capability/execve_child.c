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

FN_SETUP(parse_cmdline)
{
	FILE *fp;

	fp = CHECK_WITH(fopen("/proc/self/cmdline", "r"), _ret != NULL);

	while (CHECK_WITH(fgetc(fp), _ret != EOF) != '\0')
		;

	CHECK_WITH(fscanf(fp, "%lx%*c%lx%*c%lx%*c%lu", &effective, &permitted,
			  &inheritable, &secure_exec),
		   _ret == 4);
	CHECK_WITH(fgetc(fp), _ret == '\0');

	// Only the setgid cases pass explicit real and effective GIDs.
	int fields =
		CHECK_WITH(fscanf(fp, "%u%*c%u", &expected_gid, &expected_egid),
			   _ret == EOF || _ret == 0 || _ret == 2);
	has_expected_gids = fields == 2;

	CHECK(fclose(fp));
}
END_SETUP()

FN_TEST(check_caps)
{
	struct __user_cap_header_struct hdr;
	struct __user_cap_data_struct data[2];

	hdr.version = _LINUX_CAPABILITY_VERSION_3;
	hdr.pid = 0;

	TEST_SUCC(syscall(SYS_capget, &hdr, data));

	TEST_RES(data[0].effective | (((uint64_t)data[1].effective) << 32),
		 _ret == effective);
	TEST_RES(data[0].permitted | (((uint64_t)data[1].permitted) << 32),
		 _ret == permitted);
	TEST_RES(data[0].inheritable | (((uint64_t)data[1].inheritable) << 32),
		 _ret == inheritable);
}
END_TEST()

FN_TEST(check_auxv_credentials)
{
	TEST_RES(getauxval(AT_UID), _ret == getuid());
	TEST_RES(getauxval(AT_EUID), _ret == geteuid());
	TEST_RES(getauxval(AT_GID), _ret == getgid());
	TEST_RES(getauxval(AT_EGID), _ret == getegid());
	TEST_RES(getauxval(AT_SECURE), _ret == secure_exec);
	if (has_expected_gids) {
		TEST_RES(getgid(), _ret == expected_gid);
		TEST_RES(getegid(), _ret == expected_egid);
	}
}
END_TEST()
