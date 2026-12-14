// SPDX-License-Identifier: MPL-2.0

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "../../common/test.h"

#define BASE_DIR "/ext2/file_io_test"

static void ensure_dir(const char *path)
{
	ASSERT_RES(mkdir(path, 0755), _ret >= 0 || errno == EEXIST);
}

static void remove_dir_if_exists(const char *path)
{
	ASSERT_RES(rmdir(path), _ret == 0 || errno == ENOENT);
}

static void unlink_if_exists(const char *path)
{
	ASSERT_RES(unlink(path), _ret == 0 || errno == ENOENT);
}

FN_BEFORE_ALL(create_base_dir)
{
	ensure_dir(BASE_DIR);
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
	ASSERT_RES(read(fd, buf, sizeof(buf)), _ret == (ssize_t)strlen(msg));
	ASSERT_RES(memcmp(buf, msg, strlen(msg)), _ret == 0);
	ASSERT_SUCC(close(fd));

	unlink_if_exists(path);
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
	ASSERT_RES(read(fd, rbuf, sizeof(rbuf)), _ret == sizeof(rbuf));
	ASSERT_RES(memcmp(rbuf, wbuf, sizeof(wbuf)), _ret == 0);
	ASSERT_SUCC(close(fd));

	unlink_if_exists(path);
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
	ASSERT_RES(read(fd, rbuf, sizeof(rbuf)), _ret == sizeof(rbuf));
	ASSERT_RES(memcmp(rbuf, wbuf, sizeof(wbuf)), _ret == 0);
	ASSERT_SUCC(close(fd));

	unlink_if_exists(path);
}

FN_TEST(write_dir_fd_ebadf)
{
	const char *dir_path = BASE_DIR "/test_dir_write";

	ensure_dir(dir_path);

	int fd = ASSERT_SUCC(open(dir_path, O_RDONLY | O_DIRECTORY));
	ASSERT_ERRNO(write(fd, "x", 1), EBADF);
	ASSERT_SUCC(close(fd));

	remove_dir_if_exists(dir_path);
}
