/* SPDX-License-Identifier: MPL-2.0 */

#define _GNU_SOURCE

#include "../../common/env.h"
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#define TEST_DIR "./open_dir_test"
#define TARGET_DIR TEST_DIR "/objd"

FN_SETUP(prepare)
{
	fs_enter_test_dir();
	CHECK_WITH(mkdir(TEST_DIR, 0755), _ret == 0 || errno == EEXIST);
	CHECK_WITH(mkdir(TARGET_DIR, 0755), _ret == 0 || errno == EEXIST);
}
END_SETUP()

FN_TEST(open_creat_directory_on_existing_dir_returns_einval)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_DIRECTORY | O_RDONLY, 0644),
		   EINVAL);
}
END_TEST()

FN_TEST(open_creat_excl_directory_on_existing_dir_returns_einval)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_DIRECTORY | O_WRONLY,
			0644),
		   EINVAL);
}
END_TEST()

FN_TEST(open_creat_excl_directory_rdwr_on_existing_dir_returns_einval)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_DIRECTORY | O_RDWR,
			0644),
		   EINVAL);
}
END_TEST()

FN_TEST(open_creat_read_only_on_existing_dir_returns_eisdir)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_RDONLY, 0644), EISDIR);
}
END_TEST()

FN_TEST(open_creat_on_existing_dir_returns_eisdir)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_WRONLY, 0644), EISDIR);
}
END_TEST()

FN_TEST(open_creat_rdwr_on_existing_dir_returns_eisdir)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_RDWR, 0644), EISDIR);
}
END_TEST()

FN_TEST(open_creat_excl_read_only_on_existing_dir_returns_eexist)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_RDONLY, 0644), EEXIST);
}
END_TEST()

FN_TEST(open_creat_excl_on_existing_dir_returns_eexist)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_WRONLY, 0644), EEXIST);
}
END_TEST()

FN_TEST(open_creat_excl_rdwr_on_existing_dir_returns_eexist)
{
	TEST_ERRNO(open(TARGET_DIR, O_CREAT | O_EXCL | O_RDWR, 0644), EEXIST);
}
END_TEST()

FN_TEST(open_write_only_on_dir_returns_eisdir)
{
	TEST_ERRNO(open(TARGET_DIR, O_WRONLY), EISDIR);
}
END_TEST()

FN_TEST(open_rdwr_on_dir_returns_eisdir)
{
	TEST_ERRNO(open(TARGET_DIR, O_RDWR), EISDIR);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(rmdir(TARGET_DIR));
	CHECK(rmdir(TEST_DIR));
}
END_SETUP()
