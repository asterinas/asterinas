/* SPDX-License-Identifier: MPL-2.0 */

#include "same_inode.h"

FN_SETUP(enter_test_dir)
{
	fs_enter_test_dir();
}
END_SETUP()

FN_TEST(rename_between_hardlinks_in_same_directory_is_noop)
{
	TEST_RES(create_and_rename_hardlink("a", "b"), _ret == 0);
	CHECK(unlink("a"));
	CHECK(unlink("b"));
}
END_TEST()
