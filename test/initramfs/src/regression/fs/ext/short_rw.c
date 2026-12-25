/* SPDX-License-Identifier: MPL-2.0 */

#define _GNU_SOURCE

#include <stdbool.h>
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

	/* Only one byte is accessible. A short write must preserve the rest
	 * of the page even if a full-page overwrite could skip the disk read.
	 */
	buf[PAGE_SIZE - 1] = 'X';
	char expected[PAGE_SIZE] = TEST_DATA;
	bool partial_write = true;
#ifdef __asterinas__
	/* Journaled writes stage the accessible prefix. The non-journaled
	 * path still rejects the whole write on a user buffer fault.
	 */
	const char *journal = getenv("EXT_HAS_JOURNAL");
	ASSERT(journal != NULL);
	partial_write = strcmp(journal, "1") == 0;
#endif
	if (partial_write) {
		ASSERT_RES(write(fd, buf + PAGE_SIZE - 1, PAGE_SIZE),
			   _ret == 1);
		expected[0] = 'X';
	} else {
		ASSERT_ERRNO(write(fd, buf + PAGE_SIZE - 1, PAGE_SIZE), EFAULT);
	}
	ASSERT_RES(lseek(fd, 0, SEEK_CUR), _ret == (partial_write ? 1 : 0));
	ASSERT_RES(lseek(fd, 0, SEEK_SET), _ret == 0);
	ASSERT_RES(read(fd, buf, PAGE_SIZE),
		   _ret == PAGE_SIZE && memcmp(buf, expected, PAGE_SIZE) == 0);

	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(TEST_FILE));

	ASSERT_SUCC(munmap(buf, PAGE_SIZE));
}
