// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

#ifndef SYS_mprotect
#define SYS_mprotect __NR_mprotect
#endif

#define PAGE_SIZE 4096

/* A protection bit that is not a valid `PROT_*` flag for Asterinas. */
#define PROT_INVALID 0x20

/*
 * Linux validates `prot` only after the zero-length early return
 * (`if (!len) return 0;` precedes `arch_validate_prot`), so an invalid
 * protection value must not make a zero-length mprotect fail.
 */
FN_TEST(mprotect_zero_length_ignores_prot)
{
	char *addr = TEST_SUCC(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
				    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));

	memcpy(addr, "AB", 3);

	TEST_SUCC(mprotect(addr, 0, PROT_READ | PROT_INVALID));

	/* The zero-length call must not touch the existing mapping. */
	TEST_RES(strcmp(addr, "AB"), _ret == 0);
	addr[0] = 'C';
	TEST_RES(addr[0], _ret == 'C');

	TEST_SUCC(munmap(addr, PAGE_SIZE));
}
END_TEST()

/*
 * `prot` is an `unsigned long` on the syscall ABI and must not be truncated
 * to 32 bits: bits above bit 31 have to be rejected with EINVAL instead of
 * being silently dropped (which would turn an unknown request into a valid
 * PROT_READ request).
 */
FN_TEST(mprotect_rejects_high_prot_bits)
{
	void *addr = TEST_SUCC(mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
				    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));

	TEST_ERRNO(syscall(SYS_mprotect, addr, PAGE_SIZE,
			   (long)(PROT_READ | (1UL << 40))),
		   EINVAL);

	TEST_SUCC(munmap(addr, PAGE_SIZE));
}
END_TEST()
