// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/by_subsystem/capability.h"
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#define TRUSTED_XATTR_NAME "trusted.capability_lsm_test"

FN_TEST(trusted_xattr_requires_cap_sys_admin)
{
	pid_t pid;
	int status;

	pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		char file_template[] = "/tmp/trusted_xattrXXXXXX";
		const char initial_value[] = "secret";
		char value_buf[32] = {};
		char list_buf[128] = {};
		int file;
		ssize_t list_len;

		file = ASSERT_SUCC(mkstemp(file_template));

		ASSERT_SUCC(setxattr(file_template, TRUSTED_XATTR_NAME,
				     initial_value, sizeof(initial_value), 0));
		ASSERT_RES(getxattr(file_template, TRUSTED_XATTR_NAME,
				    value_buf, sizeof(value_buf)),
			   _ret == (ssize_t)sizeof(initial_value) &&
				   memcmp(value_buf, initial_value,
					  sizeof(initial_value)) == 0);

		list_len = ASSERT_SUCC(
			listxattr(file_template, list_buf, sizeof(list_buf)));
		ASSERT_RES(memmem(list_buf, list_len, TRUSTED_XATTR_NAME,
				  sizeof(TRUSTED_XATTR_NAME)),
			   _ret != NULL);

		drop_capability(CAP_SYS_ADMIN);

		errno = 0;
		ASSERT_RES(setxattr(file_template, TRUSTED_XATTR_NAME, "other",
				    sizeof("other"), 0),
			   _ret == -1 && errno == EPERM);
		errno = 0;
		ASSERT_RES(getxattr(file_template, TRUSTED_XATTR_NAME,
				    value_buf, sizeof(value_buf)),
			   _ret == -1 && errno == ENODATA);
		list_len = ASSERT_SUCC(
			listxattr(file_template, list_buf, sizeof(list_buf)));
		ASSERT_RES(memmem(list_buf, list_len, TRUSTED_XATTR_NAME,
				  sizeof(TRUSTED_XATTR_NAME)),
			   _ret == NULL);
		errno = 0;
		ASSERT_RES(removexattr(file_template, TRUSTED_XATTR_NAME),
			   _ret == -1 && errno == EPERM);

		ASSERT_SUCC(close(file));
		ASSERT_SUCC(unlink(file_template));
		_exit(EXIT_SUCCESS);
	}

	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFEXITED(status) &&
			   WEXITSTATUS(status) == EXIT_SUCCESS);
}
