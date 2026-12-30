// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/fcntl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <string.h>

#include "../../common/test.h"

#define PAGE_SIZE 4096
const char *filename = "testfile";

FN_TEST(mprotect_shared_writable_mapping_on_read_only_file)
{
	int fd = ASSERT_SUCC(open(filename, O_RDWR | O_CREAT | O_TRUNC, 0600));
	ASSERT_SUCC(ftruncate(fd, PAGE_SIZE));
	ASSERT_SUCC(write(fd, "AAAA", 5));

	ASSERT_SUCC(close(fd));
	fd = ASSERT_SUCC(open(filename, O_RDONLY));

	char *addr = mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED, fd, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_ERRNO(mprotect(addr, PAGE_SIZE, PROT_READ | PROT_WRITE), EACCES);

	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(filename));
}

FN_TEST(mprotect_private_writable_mapping_copy_on_write)
{
	int fd = ASSERT_SUCC(open(filename, O_RDWR | O_CREAT | O_TRUNC, 0600));
	ASSERT_SUCC(ftruncate(fd, PAGE_SIZE));
	ASSERT_SUCC(write(fd, "AAAA", 5));

	char *addr1 = mmap(NULL, PAGE_SIZE, PROT_READ, MAP_PRIVATE, fd, 0);
	ASSERT(addr1 != MAP_FAILED);
	char *addr2 = mmap(NULL, PAGE_SIZE, PROT_READ, MAP_PRIVATE, fd, 0);
	ASSERT(addr2 != MAP_FAILED);
	ASSERT(strcmp(addr1, "AAAA") == 0);
	ASSERT(strcmp(addr2, "AAAA") == 0);
	ASSERT_SUCC(mprotect(addr1, PAGE_SIZE, PROT_READ | PROT_WRITE));
	memcpy(addr1, "BBBB", 5);
	ASSERT(strcmp(addr1, "BBBB") == 0);
	ASSERT(strcmp(addr2, "AAAA") == 0);

	ASSERT_SUCC(munmap(addr1, PAGE_SIZE));
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE));
	ASSERT_SUCC(close(fd));
	ASSERT_SUCC(unlink(filename));
}

FN_TEST(mprotect_invalid_permission)
{
#define PROT_INVALID 0x20

	void *addr = mmap(NULL, PAGE_SIZE,
			  PROT_READ | PROT_WRITE | PROT_INVALID,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr != MAP_FAILED);

	ASSERT_SUCC(mprotect(addr, PAGE_SIZE, PROT_READ | PROT_EXEC));
	ASSERT_ERRNO(mprotect(addr, PAGE_SIZE, PROT_READ | PROT_INVALID),
		     EINVAL);

	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
}

FN_TEST(mprotect_merge_after_split_mapping)
{
	void *addr = mmap(NULL, 2 * PAGE_SIZE, PROT_READ | PROT_WRITE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	ASSERT(addr != MAP_FAILED);

	// Split the mapping into two.
	ASSERT_SUCC(mprotect(addr, PAGE_SIZE, PROT_READ));
	// After the first mapping is protected, the two mappings will merge.
	ASSERT_SUCC(mprotect(addr, 2 * PAGE_SIZE, PROT_READ | PROT_WRITE));

	ASSERT_SUCC(munmap(addr, 2 * PAGE_SIZE));
}
