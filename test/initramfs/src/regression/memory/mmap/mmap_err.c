// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/fcntl.h>
#include <unistd.h>

#include "../../common/test.h"

#define PAGE_SIZE 4096

static void *mmap_min_addr;
static void *valid_addr;
static void *avail_addr;
static int fd;

FN_BEFORE_ALL(init)
{
	FILE *fp;
	unsigned long val;

	fp = fopen("/proc/sys/vm/mmap_min_addr", "r");
	ASSERT(fp != NULL);
	ASSERT_RES(fscanf(fp, "%lu", &val), _ret == 1);
	ASSERT_SUCC(fclose(fp));
	mmap_min_addr = (void *)val;

	valid_addr = mmap(NULL, PAGE_SIZE * 4, PROT_READ,
			  MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
	ASSERT(valid_addr != MAP_FAILED);

	avail_addr = valid_addr + PAGE_SIZE;
	ASSERT_SUCC(munmap(avail_addr, PAGE_SIZE * 3));
	avail_addr += PAGE_SIZE;

	fd = ASSERT_SUCC(open("/proc/self/exe", O_RDONLY));
}

FN_TEST(overflow_len)
{
	errno = 0;
	ASSERT(mmap(valid_addr, ~(size_t)1, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS, 0, 0) == MAP_FAILED &&
	       errno == ENOMEM);
	errno = 0;
	ASSERT(mmap(valid_addr, ~(size_t)1, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == ENOMEM);
	errno = 0;
	ASSERT(mremap(valid_addr, ~(size_t)1, PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, ~(size_t)1, PAGE_SIZE, MREMAP_MAYMOVE) ==
		       MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, PAGE_SIZE, ~(size_t)1, 0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, PAGE_SIZE, ~(size_t)1, MREMAP_MAYMOVE) ==
		       MAP_FAILED &&
	       errno == EINVAL);
	ASSERT_ERRNO(munmap(valid_addr, ~(size_t)1), EINVAL);
	ASSERT_ERRNO(mprotect(valid_addr, ~(size_t)1, PROT_READ), ENOMEM);
	ASSERT_ERRNO(madvise(valid_addr, ~(size_t)1, MADV_NORMAL), EINVAL);
	// FIXME: Linux will "align up" `~(size_t)1` to zero, and `msync` will succeed
	// if the length is zero. This is probably a bug rather than a feature.
#ifdef __asterinas__
	ASSERT_ERRNO(msync(valid_addr, ~(size_t)1, 0), ENOMEM);
#else
	ASSERT_SUCC(msync(valid_addr, ~(size_t)1, 0));
#endif
}

FN_TEST(zero_len)
{
	errno = 0;
	ASSERT(mmap(valid_addr, 0, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, 0,
		    0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mmap(valid_addr, 0, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, 0, PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, 0, PAGE_SIZE, MREMAP_MAYMOVE) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, PAGE_SIZE, 0, 0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, PAGE_SIZE, 0, MREMAP_MAYMOVE) == MAP_FAILED &&
	       errno == EINVAL);
	ASSERT_ERRNO(munmap(valid_addr, 0), EINVAL);
	ASSERT_SUCC(mprotect(valid_addr, 0, PROT_READ));
	ASSERT_SUCC(madvise(valid_addr, 0, MADV_NORMAL));
	ASSERT_SUCC(msync(valid_addr, 0, 0));
}

FN_TEST(overflow_addr)
{
	size_t exact_len = -(size_t)valid_addr;

	for (int diff = -1; diff <= 1; ++diff) {
		size_t len = exact_len + diff;

		errno = 0;
		ASSERT(mmap(valid_addr, len, PROT_READ,
			    MAP_PRIVATE | MAP_ANONYMOUS, 0, 0) == MAP_FAILED &&
		       errno == ENOMEM);
		errno = 0;
		ASSERT(mmap(valid_addr, len, PROT_READ,
			    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
			    0) == MAP_FAILED &&
		       errno == ENOMEM);
		errno = 0;
		ASSERT(mremap(valid_addr, len, PAGE_SIZE, 0) == MAP_FAILED &&
		       errno == EINVAL);
		errno = 0;
		ASSERT(mremap(valid_addr, len, PAGE_SIZE, MREMAP_MAYMOVE) ==
			       MAP_FAILED &&
		       errno == EINVAL);
		errno = 0;
		ASSERT(mremap(valid_addr, PAGE_SIZE, len, 0) == MAP_FAILED &&
		       errno == EINVAL);
		// FIXME: Asterinas will return `ENOMEM` in this test, which differs
		// from Linux's error code.
#ifdef __asterinas__
		errno = 0;
		ASSERT(mremap(valid_addr, PAGE_SIZE, len, MREMAP_MAYMOVE) ==
			       MAP_FAILED &&
		       errno == ENOMEM);
#else
		errno = 0;
		ASSERT(mremap(valid_addr, PAGE_SIZE, len, MREMAP_MAYMOVE) ==
			       MAP_FAILED &&
		       errno == EINVAL);
#endif
		ASSERT_ERRNO(munmap(valid_addr, len), EINVAL);
		ASSERT_ERRNO(mprotect(valid_addr, len, PROT_READ), ENOMEM);
		ASSERT_ERRNO(madvise(valid_addr, len, MADV_NORMAL), EINVAL);
		ASSERT_ERRNO(msync(valid_addr, len, 0), ENOMEM);
	}
}

FN_TEST(underflow_addr)
{
	void *addr = (void *)PAGE_SIZE;
	void *addr2;

	// `mmap` without MAP_FIXED. The hint address will be rounded
	// to `mmap_min_addr`, unless it is in the first page, in which
	// case the hint will be ignored.
	addr2 = mmap(addr, PAGE_SIZE, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, 0,
		     0);
	ASSERT(addr2 == mmap_min_addr);
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE));
	addr2 = mmap(addr + 1, PAGE_SIZE, PROT_READ,
		     MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
	ASSERT(addr2 == mmap_min_addr);
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE));
	addr2 = mmap(addr - 1, PAGE_SIZE, PROT_READ,
		     MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
	ASSERT(addr2 != MAP_FAILED && addr2 != mmap_min_addr);
	ASSERT_SUCC(munmap(addr2, PAGE_SIZE));

	errno = 0;
	ASSERT(mmap(addr, PAGE_SIZE, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == EPERM);
	errno = 0;
	ASSERT(mremap(addr, PAGE_SIZE, PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == EFAULT);
	errno = 0;
	ASSERT(mremap(addr, PAGE_SIZE, PAGE_SIZE, MREMAP_MAYMOVE) ==
		       MAP_FAILED &&
	       errno == EFAULT);
	errno = 0;
	ASSERT(mremap(valid_addr, PAGE_SIZE, PAGE_SIZE, MREMAP_FIXED, addr) ==
		       MAP_FAILED &&
	       errno == EINVAL);
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
	ASSERT_ERRNO(mprotect(addr, PAGE_SIZE, PROT_READ), ENOMEM);
	ASSERT_ERRNO(madvise(addr, PAGE_SIZE, MADV_NORMAL), ENOMEM);
	ASSERT_ERRNO(msync(addr, PAGE_SIZE, 0), ENOMEM);
}

FN_TEST(unaligned_addr)
{
	void *addr;

	// `mmap` without MAP_FIXED. The hint address may not be
	// page-aligned and will be rounded down to the nearest page
	// boundary. Additionally, it will be ignored if there are
	// conflict mappings.
	addr = mmap(valid_addr + 1, PAGE_SIZE, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
	ASSERT(addr != MAP_FAILED && addr != valid_addr);
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
	addr = mmap(avail_addr + 1, PAGE_SIZE, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
	ASSERT(addr == avail_addr);
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));
	addr = mmap(avail_addr + (PAGE_SIZE - 1), PAGE_SIZE, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
	ASSERT(addr == avail_addr);
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));

	errno = 0;
	ASSERT(mmap(valid_addr + 1, PAGE_SIZE, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr + 1, PAGE_SIZE, PAGE_SIZE, 0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr + 1, PAGE_SIZE, PAGE_SIZE, MREMAP_MAYMOVE) ==
		       MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mremap(valid_addr, PAGE_SIZE, PAGE_SIZE, MREMAP_FIXED,
		      valid_addr + 1) == MAP_FAILED &&
	       errno == EINVAL);
	ASSERT_ERRNO(munmap(valid_addr + 1, PAGE_SIZE), EINVAL);
	ASSERT_ERRNO(mprotect(valid_addr + 1, PAGE_SIZE, PROT_READ), EINVAL);
	ASSERT_ERRNO(madvise(valid_addr + 1, PAGE_SIZE, MADV_NORMAL), EINVAL);
	ASSERT_ERRNO(msync(valid_addr + 1, PAGE_SIZE, 0), EINVAL);
}

FN_TEST(kernel_addr)
{
	void *addr = (void *)0xffffffffffff0000ul;

	// Some applications probe the maximum mappable address by checking whether
	// an unaligned large address returns `ENOMEM` or `EINVAL`. One example is
	// gVisor, see
	// <https://github.com/google/gvisor/blob/abf59273b7ba39536ad07ca6579c047f3101f9bb/pkg/abi/linux/mm.go#L143-L157>.
	//
	// So we must ensure that the following error code is `ENOMEM` (instead of
	// `EINVAL`), even if the address is not page-aligned.
	errno = 0;
	ASSERT(mmap(addr + 1, 512, PROT_NONE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == ENOMEM);
	errno = 0;
	ASSERT(mmap(addr + 0, 512, PROT_NONE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == ENOMEM);
	errno = 0;
	ASSERT(mmap(addr - 1, 512, PROT_NONE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == ENOMEM);

	errno = 0;
	ASSERT(mmap(valid_addr + 1, 512, PROT_NONE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mmap(valid_addr - 1, 512, PROT_NONE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0,
		    0) == MAP_FAILED &&
	       errno == EINVAL);
}

FN_TEST(overflow_offset)
{
	size_t offset = -(size_t)PAGE_SIZE - PAGE_SIZE;
	int i;
	void *addr;

	for (i = -1; i <= 1; ++i) {
		errno = 0;
		ASSERT(mmap(valid_addr, PAGE_SIZE + i, PROT_READ, MAP_PRIVATE,
			    fd, offset) == MAP_FAILED &&
		       errno == EOVERFLOW);
		errno = 0;
		ASSERT(mmap(valid_addr, PAGE_SIZE * 2 + i, PROT_READ,
			    MAP_PRIVATE, fd, offset) == MAP_FAILED &&
		       errno == EOVERFLOW);

		addr = mmap(valid_addr, PAGE_SIZE + i, PROT_READ,
			    MAP_PRIVATE | MAP_ANONYMOUS, fd, offset);
		ASSERT(addr != MAP_FAILED);
		ASSERT_SUCC(munmap(addr, PAGE_SIZE + i));
		addr = mmap(valid_addr, PAGE_SIZE * 2 + i, PROT_READ,
			    MAP_PRIVATE | MAP_ANONYMOUS, fd, offset);
		ASSERT(addr != MAP_FAILED);
		ASSERT_SUCC(munmap(addr, PAGE_SIZE * 2 + i));
	}
}

FN_TEST(unaligned_offset)
{
	errno = 0;
	ASSERT(mmap(valid_addr, PAGE_SIZE, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS, fd, 1) == MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mmap(valid_addr, PAGE_SIZE, PROT_READ,
		    MAP_PRIVATE | MAP_ANONYMOUS, fd, 2048) == MAP_FAILED &&
	       errno == EINVAL);
}

FN_TEST(mmap_flags)
{
	void *addr;

	addr = mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED | MAP_SYNC, fd, 0);
	ASSERT(addr != MAP_FAILED);
	ASSERT_SUCC(munmap(addr, PAGE_SIZE));

	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SYNC, fd, 0) ==
		       MAP_FAILED &&
	       errno == EINVAL);
	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ, MAP_SHARED_VALIDATE | MAP_SYNC,
		    fd, 0) == MAP_FAILED &&
	       errno == EOPNOTSUPP);
	errno = 0;
	ASSERT(mmap(avail_addr, PAGE_SIZE, PROT_READ,
		    MAP_SHARED_VALIDATE | MAP_FIXED_NOREPLACE, fd,
		    0) == MAP_FAILED &&
	       errno == EOPNOTSUPP);
	errno = 0;
	ASSERT(mmap(valid_addr, PAGE_SIZE, PROT_READ,
		    MAP_SHARED | MAP_FIXED_NOREPLACE, fd, 0) == MAP_FAILED &&
	       errno == EEXIST);
	errno = 0;
	ASSERT(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
		    MAP_SHARED_VALIDATE | MAP_ANONYMOUS, -1, 0) == MAP_FAILED &&
	       errno == EINVAL);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(munmap(valid_addr, PAGE_SIZE));

	ASSERT_SUCC(close(fd));
}
