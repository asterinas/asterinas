// SPDX-License-Identifier: MPL-2.0

#include <sys/mman.h>
#include <sys/fcntl.h>
#include <unistd.h>

#include "../../common/test.h"

#define PAGE_SIZE 4096

FN_TEST(mmap_beyond_the_file)
{
	const char *filename = "mmap_test_file";
	int fd = ASSERT_SUCC(open(filename, O_CREAT | O_RDWR, 0600));
	ASSERT_SUCC(ftruncate(fd, 2 * PAGE_SIZE));

	char *addr =
		ASSERT_SUCC(mmap(NULL, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_SHARED, fd, 0));
	ASSERT_RES(addr[1 * PAGE_SIZE], _ret == 0);
	// The following operation (if uncommented) would cause a segmentation fault.
	// ASSERT_RES(addr[3 * PAGE_SIZE], _ret == 0);

	ASSERT_SUCC(munmap(addr, 4 * PAGE_SIZE));

	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(filename));
}
