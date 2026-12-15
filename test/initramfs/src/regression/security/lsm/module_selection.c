// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/stat.h>

#include "../../common/lsm_cmdline.h"

static const char *YAMA_DIR_PATH = "/proc/sys/kernel/yama";
static const char *YAMA_PTRACE_SCOPE_PATH =
	"/proc/sys/kernel/yama/ptrace_scope";

static bool expect_yama_enabled(void)
{
	char lsm_param[CMDLINE_BUFFER_SIZE] = "";

	if (!find_last_cmdline_param("lsm=", lsm_param)) {
		return true;
	}

	return lsm_list_contains(lsm_param, "yama");
}

FN_TEST(yama_procfs_visibility_follows_lsm_selection)
{
	bool expect_yama = expect_yama_enabled();
	struct stat statbuf;

	if (expect_yama) {
		TEST_RES(stat(YAMA_DIR_PATH, &statbuf),
			 S_ISDIR(statbuf.st_mode));
		int fd = TEST_SUCC(open(YAMA_PTRACE_SCOPE_PATH, O_RDONLY));
		TEST_SUCC(close(fd));
	} else {
		TEST_ERRNO(stat(YAMA_DIR_PATH, &statbuf), ENOENT);
		TEST_ERRNO(open(YAMA_PTRACE_SCOPE_PATH, O_RDONLY), ENOENT);
	}
}
END_TEST()
