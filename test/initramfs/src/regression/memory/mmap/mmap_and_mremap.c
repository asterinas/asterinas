// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fcntl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <string.h>

#include "../../common/test.h"

#define PAGE_SIZE 4096

FN_TEST(mremap)
{
	char *addr =
		ASSERT_SUCC(mmap(NULL, 5 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	ASSERT_SUCC(munmap(addr + 2 * PAGE_SIZE, PAGE_SIZE));

	// The old address is not page-aligned.
	ASSERT_ERRNO(mremap(addr + 1, PAGE_SIZE, PAGE_SIZE, 0), EINVAL);

	// The old size or the new size is not page-aligned.
	ASSERT_RES(mremap(addr, 1, PAGE_SIZE, 0), _ret == addr);
	ASSERT_RES(mremap(addr, PAGE_SIZE, 1, 0), _ret == addr);

	// The new address is not page-aligned.
	ASSERT_ERRNO(mremap(addr, PAGE_SIZE, PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_FIXED,
			    addr + 2 * PAGE_SIZE + 1),
		     EINVAL);

	// The flags or the combination of the flags is invalid.
	ASSERT_ERRNO(mremap(addr, PAGE_SIZE, PAGE_SIZE, MREMAP_FIXED,
			    addr + 2 * PAGE_SIZE),
		     EINVAL);
	ASSERT_ERRNO(mremap(addr, PAGE_SIZE, PAGE_SIZE, ~0,
			    addr + 2 * PAGE_SIZE),
		     EINVAL);

	// Copying a private mapping should not be allowed. See the "BUGS" section at
	// <https://man7.org/linux/man-pages/man2/mremap.2.html>.
	ASSERT_ERRNO(mremap(addr, 0, PAGE_SIZE, 0), EINVAL);

	// There is no enough room to expand the mapping.
	ASSERT_ERRNO(mremap(addr, PAGE_SIZE, 2 * PAGE_SIZE, 0), ENOMEM);

	char *hole = addr + 2 * PAGE_SIZE;

	// There is no mapping at the old address.
	ASSERT_ERRNO(mremap(hole, 2 * PAGE_SIZE, PAGE_SIZE, 0), EFAULT);
	ASSERT_ERRNO(mremap(hole, 2 * PAGE_SIZE, PAGE_SIZE, MREMAP_MAYMOVE),
		     EFAULT);
	ASSERT_ERRNO(mremap(hole, 2 * PAGE_SIZE, PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_FIXED, addr),
		     EFAULT);
	// The new address is checked before the old mapping is looked up.
	ASSERT_ERRNO(mremap(hole, PAGE_SIZE, PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_FIXED, hole + 1),
		     EINVAL);

	ASSERT_SUCC(munmap(addr, 5 * PAGE_SIZE));
}

const char *content = "kjfkljk*wigo&h";

FN_TEST(mmap_and_mremap)
{
	char *addr =
		ASSERT_SUCC(mmap(NULL, 3 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	ASSERT_SUCC(munmap(addr, 3 * PAGE_SIZE));

	addr = ASSERT_SUCC(mmap(addr, PAGE_SIZE, PROT_READ | PROT_WRITE,
				MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1,
				0));
	strcpy(addr, content);

	char *addr2 = ASSERT_SUCC(
		mmap(addr + 2 * PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE,
		     MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0));

	char *new_addr = ASSERT_SUCC(
		mremap(addr, PAGE_SIZE, 3 * PAGE_SIZE, MREMAP_MAYMOVE));

	// Ensure that the mapping at the old address does not exist any more.
	ASSERT_ERRNO(mremap(addr, PAGE_SIZE, PAGE_SIZE, 0), EFAULT);
	// The following operation (if uncommented) would cause a segmentation fault.
	// strcpy(addr, "Writing to old address");

	ASSERT_RES(strcmp(new_addr, content), _ret == 0);
	strcpy(new_addr + PAGE_SIZE, "Writing to page 2 (new)");
	strcpy(new_addr + 2 * PAGE_SIZE, "Writing to page 3 (new)");

	ASSERT_SUCC(munmap(new_addr, 3 * PAGE_SIZE));
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE));
}

FN_TEST(mmap_and_mremap_fixed)
{
	char *addr1 =
		ASSERT_SUCC(mmap(NULL, PAGE_SIZE * 2, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	strcpy(addr1, content);

	// Unmap a target region to ensure we know it's free.
	char *addr2 = addr1 + PAGE_SIZE;
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE)); // free it for mremap

	// Remap from the first address to the second address
	ASSERT_RES(mremap(addr1, PAGE_SIZE, PAGE_SIZE,
			  MREMAP_MAYMOVE | MREMAP_FIXED, addr2),
		   _ret == addr2);
	ASSERT_RES(strcmp(addr2, content), _ret == 0);

	// Remap from the second address to the first address.
	ASSERT_RES(mremap(addr2, PAGE_SIZE, PAGE_SIZE,
			  MREMAP_MAYMOVE | MREMAP_FIXED, addr1),
		   _ret == addr1);
	ASSERT_RES(strcmp(addr1, content), _ret == 0);

	ASSERT_SUCC(munmap(addr1, PAGE_SIZE));
}

FN_TEST(mmap_and_mremap_auto_merge_anon)
{
	char *addr =
		ASSERT_SUCC(mmap(NULL, 6 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	ASSERT_SUCC(munmap(addr, 6 * PAGE_SIZE));

	ASSERT_SUCC(mmap(addr, PAGE_SIZE, PROT_READ | PROT_WRITE,
			 MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0));
	strcpy(addr, content);
	ASSERT_SUCC(mmap(addr + 2 * PAGE_SIZE, PAGE_SIZE,
			 PROT_READ | PROT_WRITE,
			 MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0));
	ASSERT_SUCC(mmap(addr + PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE,
			 MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0));

	char *new_addr = ASSERT_SUCC(mremap(addr, 3 * PAGE_SIZE, 3 * PAGE_SIZE,
					    MREMAP_MAYMOVE | MREMAP_FIXED,
					    addr + 3 * PAGE_SIZE));
	ASSERT_RES(strcmp(new_addr, content), _ret == 0);
	ASSERT_SUCC(munmap(new_addr, 3 * PAGE_SIZE));
}

FN_TEST(mmap_and_mremap_auto_merge_file)
{
	const char *filename = "mremap_test_file";
	int fd = ASSERT_SUCC(open(filename, O_CREAT | O_RDWR, 0600));
	ASSERT_SUCC(ftruncate(fd, 6 * PAGE_SIZE));

	char *addr =
		ASSERT_SUCC(mmap(NULL, 6 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE, fd, 0));
	ASSERT_SUCC(munmap(addr, 6 * PAGE_SIZE));

	ASSERT_SUCC(mmap(addr, PAGE_SIZE, PROT_READ | PROT_WRITE,
			 MAP_PRIVATE | MAP_FIXED, fd, 0));
	strcpy(addr, content);
	ASSERT_SUCC(mmap(addr + 2 * PAGE_SIZE, PAGE_SIZE,
			 PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, fd,
			 2 * PAGE_SIZE));
	ASSERT_SUCC(mmap(addr + PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE,
			 MAP_PRIVATE | MAP_FIXED, fd, PAGE_SIZE));

	char *new_addr = ASSERT_SUCC(mremap(addr, 3 * PAGE_SIZE, 3 * PAGE_SIZE,
					    MREMAP_MAYMOVE | MREMAP_FIXED,
					    addr + 3 * PAGE_SIZE));
	ASSERT_RES(strcmp(new_addr, content), _ret == 0);
	ASSERT_SUCC(munmap(new_addr, 3 * PAGE_SIZE));

	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(filename));
}

FN_TEST(mremap_may_fail_after_unmap)
{
	int fd = ASSERT_SUCC(open("/bin/sh", O_RDONLY));
	char *addr = ASSERT_SUCC(
		mmap(NULL, 5 * PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0));
	ASSERT_SUCC(munmap(addr + PAGE_SIZE, 4 * PAGE_SIZE));
	ASSERT_RES(mmap(addr + PAGE_SIZE, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0),
		   _ret == addr + PAGE_SIZE);
	ASSERT_SUCC(close(fd));

	// Shared, Anonymous, Anonymous, Anonymous, Anonymous
	// [ Page 1-3: source         ] [ Page 4-5: target  ]
	//
	// This `mremap()` will fail because Page 1 and Page 2 are of different
	// types. However, it still shrinks the source mapping and clears the
	// target mapping, so Page 3, 4, and 5 will be unmapped.

	ASSERT_ERRNO(mremap(addr, 3 * PAGE_SIZE, 2 * PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_FIXED,
			    addr + 3 * PAGE_SIZE),
		     EFAULT);
	// Page 1 and 2 still exists.
	ASSERT_RES(mremap(addr, PAGE_SIZE, PAGE_SIZE, 0), _ret == addr);
	ASSERT_RES(mremap(addr + PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0),
		   _ret == addr + PAGE_SIZE);
	// Page 3, 4, and 5 do not exist anymore.
	ASSERT_ERRNO(mremap(addr + 2 * PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0),
		     EFAULT);
	ASSERT_ERRNO(mremap(addr + 3 * PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0),
		     EFAULT);
	ASSERT_ERRNO(mremap(addr + 4 * PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0),
		     EFAULT);

	ASSERT_SUCC(munmap(addr, 5 * PAGE_SIZE));
}

FN_TEST(mremap_fails_before_unmap)
{
	char *addr =
		ASSERT_SUCC(mmap(NULL, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	for (int i = 0; i < 4; i++)
		addr[i * PAGE_SIZE] = 'a' + i;

	// Each `mremap()` below would shrink the source mapping to one page, but
	// it fails because of the new address before it unmaps anything.

	// The new range overlaps the source range, though not its first page.
	ASSERT_ERRNO(mremap(addr, 4 * PAGE_SIZE, PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_FIXED,
			    addr + 2 * PAGE_SIZE),
		     EINVAL);
	// The new address is not page-aligned.
	ASSERT_ERRNO(mremap(addr, 4 * PAGE_SIZE, PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_FIXED,
			    addr + 4 * PAGE_SIZE + 1),
		     EINVAL);
	// The new range is not in user space.
	ASSERT_ERRNO(mremap(addr, 4 * PAGE_SIZE, PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_FIXED,
			    (void *)0xffff800000000000ul),
		     EINVAL);

	// All four pages still exist and keep their contents.
	for (int i = 0; i < 4; i++) {
		char *page = addr + i * PAGE_SIZE;

		if (ASSERT_RES(mremap(page, PAGE_SIZE, PAGE_SIZE, 0),
			       _ret == page) == page)
			ASSERT_RES(page[0], _ret == 'a' + i);
	}

	ASSERT_SUCC(munmap(addr, 4 * PAGE_SIZE));
}

FN_TEST(mremap_dontunmap)
{
	char *old_addr =
		ASSERT_SUCC(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	strcpy(old_addr, "hello");

	// `MREMAP_DONTUNMAP` without `MREMAP_MAYMOVE` should fail.
	ASSERT_ERRNO(mremap(old_addr, PAGE_SIZE, PAGE_SIZE, MREMAP_DONTUNMAP,
			    0),
		     EINVAL);

	// `MREMAP_DONTUNMAP` with a different size should fail.
	ASSERT_ERRNO(mremap(old_addr, PAGE_SIZE, 2 * PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0),
		     EINVAL);

	// `MREMAP_DONTUNMAP` with unaligned sizes that would align
	// to the same page.
	ASSERT_ERRNO(mremap(old_addr, 1, PAGE_SIZE,
			    MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0),
		     EINVAL);

	// Basic `MREMAP_MAYMOVE | MREMAP_DONTUNMAP`.
	char *new_addr =
		ASSERT_SUCC(mremap(old_addr, PAGE_SIZE, PAGE_SIZE,
				   MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0));
	ASSERT_RES(strcmp(new_addr, "hello"), _ret == 0);

	// The old address is still mapped (not SIGSEGV).
	ASSERT_RES(old_addr[0], _ret == '\0');
	ASSERT_RES(old_addr[1], _ret == '\0');

	// `MREMAP_DONTUNMAP | MREMAP_FIXED`: move to a specific address,
	// keep the old mapping.
	char *target = ASSERT_SUCC(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
					MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	ASSERT_SUCC(munmap(target, PAGE_SIZE));
	strcpy(new_addr, "fixed");
	char *fixed_new = ASSERT_SUCC(mremap(
		new_addr, PAGE_SIZE, PAGE_SIZE,
		MREMAP_MAYMOVE | MREMAP_DONTUNMAP | MREMAP_FIXED, target));
	ASSERT_RES(fixed_new == target, _ret == 1);
	ASSERT_RES(strcmp(fixed_new, "fixed"), _ret == 0);

	ASSERT_SUCC(munmap(old_addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(fixed_new, PAGE_SIZE));
}

FN_TEST(mremap_dontunmap_trim)
{
	// `MREMAP_DONTUNMAP` where `old_size` is smaller than the full mapping.
	char *addr =
		ASSERT_SUCC(mmap(NULL, 3 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
	strcpy(addr, "left");
	strcpy(addr + PAGE_SIZE, "middle");
	strcpy(addr + 2 * PAGE_SIZE, "right");

	// Move only the middle page.
	char *new_addr =
		ASSERT_SUCC(mremap(addr + PAGE_SIZE, PAGE_SIZE, PAGE_SIZE,
				   MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0));
	ASSERT_RES(strcmp(new_addr, "middle"), _ret == 0);

	// The old address range is still mapped and reads as zero.
	ASSERT_RES(addr[PAGE_SIZE], _ret == '\0');

	// Left and right pages are untouched.
	ASSERT_RES(strcmp(addr, "left"), _ret == 0);
	ASSERT_RES(strcmp(addr + 2 * PAGE_SIZE, "right"), _ret == 0);

	ASSERT_SUCC(munmap(new_addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(addr, 3 * PAGE_SIZE));
}

FN_TEST(mremap_dontunmap_file_backed)
{
	const char *filename = "mremap_dontunmap_file";
	int fd = ASSERT_SUCC(open(filename, O_CREAT | O_RDWR, 0600));
	ASSERT_SUCC(write(fd, "filecontent", 11));

	char *addr = ASSERT_SUCC(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
				      MAP_PRIVATE, fd, 0));
	ASSERT_SUCC(close(fd));
	strcpy(addr, "filecontent");

	// File-backed `DONTUNMAP`: move pages, keep old file-backed mapping.
	char *new_addr =
		ASSERT_SUCC(mremap(addr, PAGE_SIZE, PAGE_SIZE,
				   MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0));
	ASSERT_RES(strcmp(new_addr, "filecontent"), _ret == 0);

	// The old address is still a file-backed mapping, and accessing it
	// reads from the file's page cache.
	char buf[12] = {};
	memcpy(buf, addr, 11);
	buf[11] = '\0';
	ASSERT_RES(strcmp(buf, "filecontent"), _ret == 0);

	ASSERT_SUCC(munmap(new_addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(new_addr, PAGE_SIZE));
	ASSERT_SUCC(unlink(filename));
}
