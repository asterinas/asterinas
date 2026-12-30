// SPDX-License-Identifier: MPL-2.0

#include <sys/mman.h>

#include "../../common/test.h"

static char *start_addr;

#define PAGE_SIZE 4096

FN_BEFORE_ALL(init)
{
	start_addr = mmap(NULL, PAGE_SIZE * 4, PROT_READ,
			  MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
	ASSERT(start_addr != MAP_FAILED);

	ASSERT_SUCC(munmap(start_addr + PAGE_SIZE * 2, PAGE_SIZE));
}

FN_TEST(mprotect)
{
	// `mprotect` takes effect only for pages before the hole.
	ASSERT_ERRNO(mprotect(start_addr + PAGE_SIZE, PAGE_SIZE * 3,
			      PROT_READ | PROT_WRITE),
		     ENOMEM);
	start_addr[PAGE_SIZE] = 12;
	ASSERT(start_addr[PAGE_SIZE] == 12);

	ASSERT_ERRNO(mprotect(start_addr + PAGE_SIZE * 2, PAGE_SIZE * 2,
			      PROT_READ | PROT_WRITE),
		     ENOMEM);
	ASSERT_SUCC(mprotect(start_addr + PAGE_SIZE * 3, PAGE_SIZE,
			     PROT_READ | PROT_WRITE));
	start_addr[PAGE_SIZE * 3] = 45;
	ASSERT(start_addr[PAGE_SIZE * 3] == 45);
}

FN_TEST(madvise)
{
	char *before_hole = start_addr + PAGE_SIZE;
	char *after_hole = start_addr + PAGE_SIZE * 3;

	// A fresh worker starts with zero-filled pages, so dirty both sides
	// of the hole before checking that `MADV_DONTNEED` clears them.
	ASSERT_SUCC(mprotect(before_hole, PAGE_SIZE, PROT_READ | PROT_WRITE));
	ASSERT_SUCC(mprotect(after_hole, PAGE_SIZE, PROT_READ | PROT_WRITE));
	*before_hole = 12;
	*after_hole = 45;

	ASSERT_ERRNO(madvise(before_hole, PAGE_SIZE * 3, MADV_DONTNEED),
		     ENOMEM);
	ASSERT(*before_hole == 0);
	ASSERT(*after_hole == 0);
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
