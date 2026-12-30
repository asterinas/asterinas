// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "../../common/test.h"
#include "fs_test.h"

#define BASE_DIR EXT_TEST_ROOT "/file_io_test"

FN_BEFORE_ALL(create_base_dir)
{
	ASSERT_SUCC(mkdir(BASE_DIR, 0755));
}

FN_TEST(write_close_reopen_read)
{
	const char *path = BASE_DIR "/test_write_read";
	const char *msg = "hello world";
	char buf[64] = { 0 };

	int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644));
	ASSERT_RES(write(fd, msg, strlen(msg)), _ret == (ssize_t)strlen(msg));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(path, O_RDONLY));
	ASSERT_RES(read(fd, buf, sizeof(buf)),
		   _ret == (ssize_t)strlen(msg) &&
			   memcmp(buf, msg, strlen(msg)) == 0);
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(unlink(path));
}

FN_TEST(write_partial_block)
{
	const char *path = BASE_DIR "/test_partial_block";
	char wbuf[100];
	char rbuf[100];

	memset(wbuf, 'A', sizeof(wbuf));

	int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644));
	ASSERT_RES(write(fd, wbuf, sizeof(wbuf)), _ret == sizeof(wbuf));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(path, O_RDONLY));
	ASSERT_RES(read(fd, rbuf, sizeof(rbuf)),
		   _ret == sizeof(rbuf) &&
			   memcmp(rbuf, wbuf, sizeof(wbuf)) == 0);
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(unlink(path));
}

FN_TEST(write_cross_block)
{
	const char *path = BASE_DIR "/test_cross_block";
	char wbuf[8192];
	char rbuf[8192];

	for (int i = 0; i < (int)sizeof(wbuf); i++)
		wbuf[i] = (char)(i & 0xff);

	int fd = ASSERT_SUCC(open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644));
	ASSERT_RES(write(fd, wbuf, sizeof(wbuf)), _ret == sizeof(wbuf));
	ASSERT_SUCC(close(fd));

	fd = ASSERT_SUCC(open(path, O_RDONLY));
	ASSERT_RES(read(fd, rbuf, sizeof(rbuf)),
		   _ret == sizeof(rbuf) &&
			   memcmp(rbuf, wbuf, sizeof(wbuf)) == 0);
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(unlink(path));
}

FN_TEST(write_dir_fd_ebadf)
{
	const char *dir_path = BASE_DIR "/test_dir_write";

	ASSERT_SUCC(mkdir(dir_path, 0755));

	int fd = ASSERT_SUCC(open(dir_path, O_RDONLY | O_DIRECTORY));
	ASSERT_ERRNO(write(fd, "x", 1), EBADF);
	ASSERT_SUCC(close(fd));

	ASSERT_SUCC(rmdir(dir_path));
}

FN_AFTER_ALL(cleanup_base_dir)
{
	ASSERT_SUCC(rmdir(BASE_DIR));
}
