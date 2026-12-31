// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <sys/prctl.h>

#include "../../common/test.h"

FN_TEST(prctl_set_keepcaps_rejects_high_bits)
{
	TEST_ERRNO(prctl(PR_SET_KEEPCAPS, 0x100000000UL, 0, 0, 0), EINVAL);
	TEST_ERRNO(prctl(PR_SET_KEEPCAPS, 2, 0, 0, 0), EINVAL);
	TEST_SUCC(prctl(PR_SET_KEEPCAPS, 1, 0, 0, 0));
	TEST_RES(prctl(PR_GET_KEEPCAPS, 0, 0, 0, 0), _ret == 1);
	TEST_SUCC(prctl(PR_SET_KEEPCAPS, 0, 0, 0, 0));
}
END_TEST()
