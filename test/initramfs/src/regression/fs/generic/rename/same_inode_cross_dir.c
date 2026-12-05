/* SPDX-License-Identifier: MPL-2.0 */

#include "same_inode.h"

FN_SETUP(enter_test_dir)
{
	fs_enter_test_dir();
}
END_SETUP()

FN_TEST(rename_between_hardlinks_in_different_directories_is_noop)
{
	CHECK(mkdir("source", 0755));
	CHECK(mkdir("target", 0755));
	TEST_RES(create_and_rename_hardlink("source/a", "target/b"), _ret == 0);
	CHECK(unlink("source/a"));
	CHECK(unlink("target/b"));
	CHECK(rmdir("source"));
	CHECK(rmdir("target"));
}
END_TEST()
