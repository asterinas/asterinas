/* SPDX-License-Identifier: MPL-2.0 */

#define _GNU_SOURCE

#include <fcntl.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define TEST_DIR EXT_TEST_ROOT "/open_dir_test"
#define TARGET_DIR TEST_DIR "/objd"

FN_BEFORE_ALL(prepare)
{
	ASSERT_SUCC(mkdir(TEST_DIR, 0755));
	ASSERT_SUCC(mkdir(TARGET_DIR, 0755));
}

FN_TEST(open_creat_directory_on_existing_dir_returns_einval)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_DIRECTORY | O_RDONLY, 0644),
		     EINVAL);
}

FN_TEST(open_creat_excl_directory_on_existing_dir_returns_einval)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_DIRECTORY | O_WRONLY,
			  0644),
		     EINVAL);
}

FN_TEST(open_creat_excl_directory_rdwr_on_existing_dir_returns_einval)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_DIRECTORY | O_RDWR,
			  0644),
		     EINVAL);
}

FN_TEST(open_creat_read_only_on_existing_dir_returns_eisdir)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_RDONLY, 0644), EISDIR);
}

FN_TEST(open_creat_on_existing_dir_returns_eisdir)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_WRONLY, 0644), EISDIR);
}

FN_TEST(open_creat_rdwr_on_existing_dir_returns_eisdir)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_RDWR, 0644), EISDIR);
}

FN_TEST(open_creat_excl_read_only_on_existing_dir_returns_eexist)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_RDONLY, 0644),
		     EEXIST);
}

FN_TEST(open_creat_excl_on_existing_dir_returns_eexist)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_WRONLY, 0644),
		     EEXIST);
}

FN_TEST(open_creat_excl_rdwr_on_existing_dir_returns_eexist)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_RDWR, 0644), EEXIST);
}

FN_TEST(open_write_only_on_dir_returns_eisdir)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_WRONLY), EISDIR);
}

FN_TEST(open_rdwr_on_dir_returns_eisdir)
{
	ASSERT_ERRNO(open(TARGET_DIR, O_RDWR), EISDIR);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(rmdir(TARGET_DIR));
	ASSERT_SUCC(rmdir(TEST_DIR));
}
