// SPDX-License-Identifier: MPL-2.0

#include <sys/mman.h>

#include "../../common/test.h"

static char *start_addr;

#define PAGE_SIZE 4096

FN_BEFORE_ALL(init)
{
	start_addr = ASSERT_RES(mmap(NULL, PAGE_SIZE * 4, PROT_READ,
				     MAP_PRIVATE | MAP_ANONYMOUS, 0, 0),
				_ret != MAP_FAILED);

	ASSERT_SUCC(munmap(start_addr + PAGE_SIZE * 2, PAGE_SIZE));
}

FN_TEST(mprotect)
{
	// `mprotect` takes effect only for pages before the hole.
	ASSERT_ERRNO(mprotect(start_addr + PAGE_SIZE, PAGE_SIZE * 3,
			      PROT_READ | PROT_WRITE),
		     ENOMEM);
	ASSERT_RES(start_addr[PAGE_SIZE] = 12, start_addr[PAGE_SIZE] == 12);

	ASSERT_ERRNO(mprotect(start_addr + PAGE_SIZE * 2, PAGE_SIZE * 2,
			      PROT_READ | PROT_WRITE),
		     ENOMEM);
	ASSERT_SUCC(mprotect(start_addr + PAGE_SIZE * 3, PAGE_SIZE,
			     PROT_READ | PROT_WRITE));
	ASSERT_RES(start_addr[PAGE_SIZE * 3] = 45,
		   start_addr[PAGE_SIZE * 3] == 45);
}

FN_TEST(madvise)
{
	// `madvise` takes effect for pages before and after the hole.
	ASSERT_ERRNO(madvise(start_addr + PAGE_SIZE, PAGE_SIZE * 3,
			     MADV_DONTNEED),
		     ENOMEM);

	ASSERT_RES(start_addr[PAGE_SIZE], _ret == 0);
	ASSERT_RES(start_addr[PAGE_SIZE * 3], _ret == 0);
}

FN_TEST(msync)
{
	ASSERT_ERRNO(msync(start_addr + PAGE_SIZE, PAGE_SIZE * 3, 0), ENOMEM);
	ASSERT_ERRNO(msync(start_addr + PAGE_SIZE * 2, PAGE_SIZE * 2, 0),
		     ENOMEM);
	ASSERT_SUCC(msync(start_addr + PAGE_SIZE * 3, PAGE_SIZE, 0));
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(munmap(start_addr, PAGE_SIZE * 4));
}
