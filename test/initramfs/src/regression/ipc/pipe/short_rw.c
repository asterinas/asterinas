// SPDX-License-Identifier: MPL-2.0

#include <unistd.h>
#include <sys/mman.h>

#include "../../common/test.h"

#define PAGE_SIZE 4096

static void *page;
static int rfd, wfd;

FN_BEFORE_ALL(short_read_and_write)
{
	int fildes[2];

	page = mmap((void *)0x20000000, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANON | MAP_FIXED, -1, 0);
	ASSERT_SUCC(page == NULL ? -1 : 0);

	ASSERT_SUCC(pipe(fildes));
	rfd = fildes[0];
	wfd = fildes[1];

	ASSERT_RES(write(wfd, "ab", 2), _ret == 2);
}

FN_TEST(short_read_and_write)
{
	char *buf = page + PAGE_SIZE - 1;
	buf[0] = 'x';

	ASSERT_ERRNO(read(rfd, buf, 2), EFAULT);

	ASSERT_RES(read(rfd, buf, 1), _ret == 1 && buf[0] == 'a');

	ASSERT_ERRNO(write(wfd, buf, 2), EFAULT);

	ASSERT_RES(write(wfd, buf, 1), _ret == 1);
}
