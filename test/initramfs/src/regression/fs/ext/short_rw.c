/* SPDX-License-Identifier: MPL-2.0 */

#define _GNU_SOURCE

#include <unistd.h>
#include <sys/mman.h>
#include <sys/fcntl.h>

#include "../../common/test.h"
#include "fs_test.h"

#define PAGE_SIZE 4096

#define TEST_FILE EXT_TEST_ROOT "/short_rw"
#define TEST_DATA "abcdefg"

FN_TEST(short_write_should_not_leak_uninit_cache_page)
{
	char *buf;
	int fd;

	buf = mmap(NULL, PAGE_SIZE * 2, PROT_READ | PROT_WRITE,
		   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(buf != MAP_FAILED);
	ASSERT_SUCC(munmap(buf + PAGE_SIZE, PAGE_SIZE));

	// Write a page to the disk via O_DIRECT.
	fd = ASSERT_SUCC(
		open(TEST_FILE, O_WRONLY | O_DIRECT | O_CREAT | O_TRUNC, 0644));
	strcpy(buf, TEST_DATA);
	ASSERT_RES(write(fd, buf, PAGE_SIZE), _ret == 4096);
	ASSERT_SUCC(close(fd));

	memset(buf, 0, PAGE_SIZE);

	fd = ASSERT_SUCC(open(TEST_FILE, O_RDWR));

	// If it succeeds, it will overwrite a page in the page cache.
	// As an optimization, the page does not need to be loaded from the disk.
	// However, if it is a short write and fails, the page will be left uninitialized.
	buf[PAGE_SIZE - 1] = 'X';
	/* FIXME: Linux writes the accessible byte before encountering the
	 * unmapped page. Asterinas rejects the buffer without writing any byte.
	 * Remove the conditional when partial user-buffer writes match Linux.
	 */
#ifdef __asterinas__
	ASSERT_ERRNO(write(fd, buf + PAGE_SIZE - 1, PAGE_SIZE), EFAULT);
	ASSERT_RES(lseek(fd, 0, SEEK_CUR), _ret == 0);
	ASSERT_RES(read(fd, buf, PAGE_SIZE),
		   _ret == PAGE_SIZE && strcmp(buf, TEST_DATA) == 0);
#else
	ASSERT_RES(write(fd, buf + PAGE_SIZE - 1, PAGE_SIZE), _ret == 1);
	ASSERT_RES(lseek(fd, 0, SEEK_CUR), _ret == 1);
	ASSERT_RES(lseek(fd, 0, SEEK_SET), _ret == 0);
	ASSERT_RES(read(fd, buf, PAGE_SIZE),
		   _ret == PAGE_SIZE && buf[0] == 'X' &&
			   memcmp(buf + 1, TEST_DATA + 1,
				  sizeof(TEST_DATA) - 1) == 0);
#endif

	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(TEST_FILE));

	ASSERT_SUCC(munmap(buf, PAGE_SIZE));
}
