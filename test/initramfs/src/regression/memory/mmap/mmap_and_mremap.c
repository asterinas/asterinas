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
	char *addr = mmap(NULL, 5 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(munmap(addr + 2 * PAGE_SIZE, PAGE_SIZE));

	// The old address is not page-aligned.
	errno = 0;
	ASSERT(mremap(addr + 1, PAGE_SIZE, PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == EINVAL);

	// The old size or the new size is not page-aligned.
	ASSERT(mremap(addr, 1, PAGE_SIZE, 0) == addr);
	ASSERT(mremap(addr, PAGE_SIZE, 1, 0) == addr);

	// The new address is not page-aligned.
	errno = 0;
	ASSERT(mremap(addr, PAGE_SIZE, PAGE_SIZE, MREMAP_MAYMOVE | MREMAP_FIXED,
		      addr + 2 * PAGE_SIZE + 1) == MAP_FAILED &&
	       errno == EINVAL);

	// The flags or the combination of the flags is invalid.
	errno = 0;
	ASSERT(mremap(addr, PAGE_SIZE, PAGE_SIZE, MREMAP_FIXED,
		      addr + 2 * PAGE_SIZE) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(addr, PAGE_SIZE, PAGE_SIZE, ~0, addr + 2 * PAGE_SIZE) ==
		       MAP_FAILED &&
	       errno == EINVAL);

	// Copying a private mapping should not be allowed. See the "BUGS" section at
	// <https://man7.org/linux/man-pages/man2/mremap.2.html>.
	errno = 0;
	ASSERT(mremap(addr, 0, PAGE_SIZE, 0) == MAP_FAILED && errno == EINVAL);

	// There is no enough room to expand the mapping.
	errno = 0;
	ASSERT(mremap(addr, PAGE_SIZE, 2 * PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == ENOMEM);

	char *hole = addr + 2 * PAGE_SIZE;

	// There is no mapping at the old address.
	errno = 0;
	ASSERT(mremap(hole, 2 * PAGE_SIZE, PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == EFAULT);
	errno = 0;
	ASSERT(mremap(hole, 2 * PAGE_SIZE, PAGE_SIZE, MREMAP_MAYMOVE) ==
		       MAP_FAILED &&
	       errno == EFAULT);
	errno = 0;
	ASSERT(mremap(hole, 2 * PAGE_SIZE, PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_FIXED, addr) == MAP_FAILED &&
	       errno == EFAULT);
	// The new address is checked before the old mapping is looked up.
	errno = 0;
	ASSERT(mremap(hole, PAGE_SIZE, PAGE_SIZE, MREMAP_MAYMOVE | MREMAP_FIXED,
		      hole + 1) == MAP_FAILED &&
	       errno == EINVAL);

	ASSERT_SUCC(munmap(addr, 5 * PAGE_SIZE));
}

const char *content = "kjfkljk*wigo&h";

FN_TEST(mmap_and_mremap)
{
	char *addr = mmap(NULL, 3 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(munmap(addr, 3 * PAGE_SIZE));

	addr = mmap(addr, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
	ASSERT(addr != MAP_FAILED);
	strcpy(addr, content);

	char *addr2 = mmap(addr + 2 * PAGE_SIZE, PAGE_SIZE,
			   PROT_READ | PROT_WRITE,
			   MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
	ASSERT(addr2 != MAP_FAILED);

	char *new_addr = mremap(addr, PAGE_SIZE, 3 * PAGE_SIZE, MREMAP_MAYMOVE);
	ASSERT(new_addr != MAP_FAILED);

	// Ensure that the mapping at the old address does not exist any more.
	errno = 0;
	ASSERT(mremap(addr, PAGE_SIZE, PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == EFAULT);
	// The following operation (if uncommented) would cause a segmentation fault.
	// strcpy(addr, "Writing to old address");

	ASSERT(strcmp(new_addr, content) == 0);
	strcpy(new_addr + PAGE_SIZE, "Writing to page 2 (new)");
	strcpy(new_addr + 2 * PAGE_SIZE, "Writing to page 3 (new)");

	ASSERT_SUCC(munmap(new_addr, 3 * PAGE_SIZE));
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE));
}

FN_TEST(mmap_and_mremap_fixed)
{
	char *addr1 = mmap(NULL, PAGE_SIZE * 2, PROT_READ | PROT_WRITE,
			   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr1 != MAP_FAILED);
	strcpy(addr1, content);

	// Unmap a target region to ensure we know it's free.
	char *addr2 = addr1 + PAGE_SIZE;
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE)); // free it for mremap

	// Remap from the first address to the second address
	ASSERT(mremap(addr1, PAGE_SIZE, PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_FIXED, addr2) == addr2);
	ASSERT(strcmp(addr2, content) == 0);

	// Remap from the second address to the first address.
	ASSERT(mremap(addr2, PAGE_SIZE, PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_FIXED, addr1) == addr1);
	ASSERT(strcmp(addr1, content) == 0);

	ASSERT_SUCC(munmap(addr1, PAGE_SIZE));
}

FN_TEST(mmap_and_mremap_auto_merge_anon)
{
	char *addr = mmap(NULL, 6 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(munmap(addr, 6 * PAGE_SIZE));

	ASSERT(mmap(addr, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1,
		    0) != MAP_FAILED);
	strcpy(addr, content);
	ASSERT(mmap(addr + 2 * PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1,
		    0) != MAP_FAILED);
	ASSERT(mmap(addr + PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1,
		    0) != MAP_FAILED);

	char *new_addr = mremap(addr, 3 * PAGE_SIZE, 3 * PAGE_SIZE,
				MREMAP_MAYMOVE | MREMAP_FIXED,
				addr + 3 * PAGE_SIZE);
	ASSERT(new_addr != MAP_FAILED);
	ASSERT(strcmp(new_addr, content) == 0);
	ASSERT_SUCC(munmap(new_addr, 3 * PAGE_SIZE));
}

FN_TEST(mmap_and_mremap_auto_merge_file)
{
	const char *filename = "mremap_test_file";
	int fd = ASSERT_SUCC(open(filename, O_CREAT | O_RDWR, 0600));
	ASSERT_SUCC(ftruncate(fd, 6 * PAGE_SIZE));

	char *addr = mmap(NULL, 6 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE, fd, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(munmap(addr, 6 * PAGE_SIZE));

	ASSERT(mmap(addr, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_FIXED, fd, 0) != MAP_FAILED);
	strcpy(addr, content);
	ASSERT(mmap(addr + 2 * PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_FIXED, fd, 2 * PAGE_SIZE) != MAP_FAILED);
	ASSERT(mmap(addr + PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_FIXED, fd, PAGE_SIZE) != MAP_FAILED);

	char *new_addr = mremap(addr, 3 * PAGE_SIZE, 3 * PAGE_SIZE,
				MREMAP_MAYMOVE | MREMAP_FIXED,
				addr + 3 * PAGE_SIZE);
	ASSERT(new_addr != MAP_FAILED);
	ASSERT(strcmp(new_addr, content) == 0);
	ASSERT_SUCC(munmap(new_addr, 3 * PAGE_SIZE));

	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(filename));
}

FN_TEST(mremap_may_fail_after_unmap)
{
	int fd = ASSERT_SUCC(open("/bin/sh", O_RDONLY));
	char *addr = mmap(NULL, 5 * PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(munmap(addr + PAGE_SIZE, 4 * PAGE_SIZE));
	ASSERT(mmap(addr + PAGE_SIZE, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1,
		    0) == addr + PAGE_SIZE);
	ASSERT_SUCC(close(fd));

	// Shared, Anonymous, Anonymous, Anonymous, Anonymous
	// [ Page 1-3: source         ] [ Page 4-5: target  ]
	//
	// This `mremap()` will fail because Page 1 and Page 2 are of different
	// types. However, it still shrinks the source mapping and clears the
	// target mapping, so Page 3, 4, and 5 will be unmapped.

	errno = 0;
	ASSERT(mremap(addr, 3 * PAGE_SIZE, 2 * PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_FIXED,
		      addr + 3 * PAGE_SIZE) == MAP_FAILED &&
	       errno == EFAULT);
	// Page 1 and 2 still exists.
	ASSERT(mremap(addr, PAGE_SIZE, PAGE_SIZE, 0) == addr);
	ASSERT(mremap(addr + PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0) ==
	       addr + PAGE_SIZE);
	// Page 3, 4, and 5 do not exist anymore.
	errno = 0;
	ASSERT(mremap(addr + 2 * PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0) ==
		       MAP_FAILED &&
	       errno == EFAULT);
	errno = 0;
	ASSERT(mremap(addr + 3 * PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0) ==
		       MAP_FAILED &&
	       errno == EFAULT);
	errno = 0;
	ASSERT(mremap(addr + 4 * PAGE_SIZE, PAGE_SIZE, PAGE_SIZE, 0) ==
		       MAP_FAILED &&
	       errno == EFAULT);

	ASSERT_SUCC(munmap(addr, 5 * PAGE_SIZE));
}

FN_TEST(mremap_fails_before_unmap)
{
	char *addr = mmap(NULL, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr != MAP_FAILED);
	for (int i = 0; i < 4; i++)
		addr[i * PAGE_SIZE] = 'a' + i;

	// Each `mremap()` below would shrink the source mapping to one page, but
	// it fails because of the new address before it unmaps anything.

	// The new range overlaps the source range, though not its first page.
	errno = 0;
	ASSERT(mremap(addr, 4 * PAGE_SIZE, PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_FIXED,
		      addr + 2 * PAGE_SIZE) == MAP_FAILED &&
	       errno == EINVAL);
	// The new address is not page-aligned.
	errno = 0;
	ASSERT(mremap(addr, 4 * PAGE_SIZE, PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_FIXED,
		      addr + 4 * PAGE_SIZE + 1) == MAP_FAILED &&
	       errno == EINVAL);
	// The new range is not in user space.
	errno = 0;
	ASSERT(mremap(addr, 4 * PAGE_SIZE, PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_FIXED,
		      (void *)0xffff800000000000ul) == MAP_FAILED &&
	       errno == EINVAL);

	// All four pages still exist and keep their contents.
	for (int i = 0; i < 4; i++) {
		char *page = addr + i * PAGE_SIZE;

		ASSERT(mremap(page, PAGE_SIZE, PAGE_SIZE, 0) == page);
		ASSERT(page[0] == 'a' + i);
	}

	ASSERT_SUCC(munmap(addr, 4 * PAGE_SIZE));
}

FN_TEST(mremap_dontunmap)
{
	char *old_addr = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
			      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(old_addr != MAP_FAILED);
	strcpy(old_addr, "hello");

	// `MREMAP_DONTUNMAP` without `MREMAP_MAYMOVE` should fail.
	errno = 0;
	ASSERT(mremap(old_addr, PAGE_SIZE, PAGE_SIZE, MREMAP_DONTUNMAP, 0) ==
		       MAP_FAILED &&
	       errno == EINVAL);

	// `MREMAP_DONTUNMAP` with a different size should fail.
	errno = 0;
	ASSERT(mremap(old_addr, PAGE_SIZE, 2 * PAGE_SIZE,
		      MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0) == MAP_FAILED &&
	       errno == EINVAL);

	// `MREMAP_DONTUNMAP` with unaligned sizes that would align
	// to the same page.
	errno = 0;
	ASSERT(mremap(old_addr, 1, PAGE_SIZE, MREMAP_MAYMOVE | MREMAP_DONTUNMAP,
		      0) == MAP_FAILED &&
	       errno == EINVAL);

	// Basic `MREMAP_MAYMOVE | MREMAP_DONTUNMAP`.
	char *new_addr = mremap(old_addr, PAGE_SIZE, PAGE_SIZE,
				MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0);
	ASSERT(new_addr != MAP_FAILED);
	ASSERT(strcmp(new_addr, "hello") == 0);

	// The old address is still mapped (not SIGSEGV).
	ASSERT(old_addr[0] == '\0');
	ASSERT(old_addr[1] == '\0');

	// `MREMAP_DONTUNMAP | MREMAP_FIXED`: move to a specific address,
	// keep the old mapping.
	char *target = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
			    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(target != MAP_FAILED);
	ASSERT_SUCC(munmap(target, PAGE_SIZE));
	strcpy(new_addr, "fixed");
	char *fixed_new = mremap(
		new_addr, PAGE_SIZE, PAGE_SIZE,
		MREMAP_MAYMOVE | MREMAP_DONTUNMAP | MREMAP_FIXED, target);
	ASSERT(fixed_new != MAP_FAILED);
	ASSERT(fixed_new == target);
	ASSERT(strcmp(fixed_new, "fixed") == 0);

	ASSERT_SUCC(munmap(old_addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(fixed_new, PAGE_SIZE));
}

FN_TEST(mremap_dontunmap_trim)
{
	// `MREMAP_DONTUNMAP` where `old_size` is smaller than the full mapping.
	char *addr = mmap(NULL, 3 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr != MAP_FAILED);
	strcpy(addr, "left");
	strcpy(addr + PAGE_SIZE, "middle");
	strcpy(addr + 2 * PAGE_SIZE, "right");

	// Move only the middle page.
	char *new_addr = mremap(addr + PAGE_SIZE, PAGE_SIZE, PAGE_SIZE,
				MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0);
	ASSERT(new_addr != MAP_FAILED);
	ASSERT(strcmp(new_addr, "middle") == 0);

	// The old address range is still mapped and reads as zero.
	ASSERT(addr[PAGE_SIZE] == '\0');

	// Left and right pages are untouched.
	ASSERT(strcmp(addr, "left") == 0);
	ASSERT(strcmp(addr + 2 * PAGE_SIZE, "right") == 0);

	ASSERT_SUCC(munmap(new_addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(addr, 3 * PAGE_SIZE));
}

FN_TEST(mremap_dontunmap_file_backed)
{
	const char *filename = "mremap_dontunmap_file";
	int fd = ASSERT_SUCC(open(filename, O_CREAT | O_RDWR, 0600));
	ASSERT_SUCC(write(fd, "filecontent", 11));

	char *addr = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE,
			  fd, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(close(fd));
	strcpy(addr, "filecontent");

	// File-backed `DONTUNMAP`: move pages, keep old file-backed mapping.
	char *new_addr = mremap(addr, PAGE_SIZE, PAGE_SIZE,
				MREMAP_MAYMOVE | MREMAP_DONTUNMAP, 0);
	ASSERT(new_addr != MAP_FAILED);
	ASSERT(strcmp(new_addr, "filecontent") == 0);

	// The old address is still a file-backed mapping, and accessing it
	// reads from the file's page cache.
	char buf[12] = {};
	memcpy(buf, addr, 11);
	buf[11] = '\0';
	ASSERT(strcmp(buf, "filecontent") == 0);

	ASSERT_SUCC(munmap(new_addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
	ASSERT_SUCC(munmap(new_addr, PAGE_SIZE));
	ASSERT_SUCC(unlink(filename));
}
