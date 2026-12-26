// SPDX-License-Identifier: MPL-2.0

#include <unistd.h>

#include "../../common/test.h"

FN_TEST(lseek_bad_fd_before_whence)
{
	TEST(lseek(-1, 0, 99), EBADF, _ret == -1);
}
END_TEST()
