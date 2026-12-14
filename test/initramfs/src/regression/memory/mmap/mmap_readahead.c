// SPDX-License-Identifier: MPL-2.0

#include <sys/mman.h>
#include <sys/fcntl.h>
#include <unistd.h>

#include "../../common/test.h"

#define FILE_NAME "/tmp/mmap_readahead.txt"

#define PAGE_SIZE 4096
#define NR_PAGES 16

static char *addr;

FN_BEFORE_ALL(mmap_readahead)
{
	int fd;

	fd = ASSERT_SUCC(open(FILE_NAME, O_RDWR | O_CREAT, 0666));
	ASSERT_SUCC(unlink(FILE_NAME));

	ASSERT_SUCC(ftruncate(fd, PAGE_SIZE * NR_PAGES));

	addr = ASSERT_RES(mmap(NULL, PAGE_SIZE * NR_PAGES,
			       PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0),
			  _ret != MAP_FAILED);
}

FN_TEST(mmap_readahead)
{
	int i;

	for (i = 0; i < NR_PAGES; ++i) {
		ASSERT_RES(addr[i * PAGE_SIZE], _ret == 0);
	}
}
