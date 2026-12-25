// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <asm/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"
#include "../../common/by_subsystem/yama_ptrace_scope.h"

#define RFLAGS_INTERRUPT_FLAG (1UL << 9)
#define USER_REG_OFFSET(field) offsetof(struct user_regs_struct, field)
#define USER_DEBUG_REG_OFFSET(index) offsetof(struct user, u_debugreg[(index)])
#define NON_USER_VA 0x800000000000UL

/* Only errno distinguishes a valid all-ones word from a failed peek. */
static unsigned long peek_user(pid_t pid, unsigned long offset)
{
	errno = 0;
	long word = ptrace(PTRACE_PEEKUSER, pid, offset, 0);
	int error = errno;
	ASSERT(error == 0);
	return word;
}

FN_TEST(read_write_regs)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		ASSERT_SUCC(ptrace(PTRACE_TRACEME, 0, 0, 0));
		ASSERT_SUCC(raise(SIGSTOP));
		exit(0);
	}

	int status = 0;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);

	// Values written by POKEUSER should be visible to PEEKUSER.
	const uint64_t rax_off = USER_REG_OFFSET(rax);
	uint64_t rax_old = peek_user(pid, rax_off);
	uint64_t rax_new = rax_old + 233333;
	ASSERT_SUCC(ptrace(PTRACE_POKEUSER, pid, rax_off, rax_new));
	ASSERT(peek_user(pid, rax_off) == rax_new);
	ASSERT_SUCC(ptrace(PTRACE_POKEUSER, pid, rax_off, rax_old));

	// PEEKUSER should match GETREGS field-by-field.
	struct user_regs_struct regs = { 0 };
	ASSERT_SUCC(ptrace(PTRACE_GETREGS, pid, 0, &regs));

#define FOR_EACH_USER_REG(MACRO) \
	MACRO(r15);              \
	MACRO(r14);              \
	MACRO(r13);              \
	MACRO(r12);              \
	MACRO(rbp);              \
	MACRO(rbx);              \
	MACRO(r11);              \
	MACRO(r10);              \
	MACRO(r9);               \
	MACRO(r8);               \
	MACRO(rax);              \
	MACRO(rcx);              \
	MACRO(rdx);              \
	MACRO(rsi);              \
	MACRO(rdi);              \
	MACRO(orig_rax);         \
	MACRO(rip);              \
	MACRO(cs);               \
	MACRO(eflags);           \
	MACRO(rsp);              \
	MACRO(ss);               \
	MACRO(fs_base);          \
	MACRO(gs_base);          \
	MACRO(ds);               \
	MACRO(es);               \
	MACRO(fs);               \
	MACRO(gs);

#define CHECK_PEEK_MATCH(field)                                               \
	{                                                                     \
		ASSERT(peek_user(pid, USER_REG_OFFSET(field)) == regs.field); \
	}

	FOR_EACH_USER_REG(CHECK_PEEK_MATCH);

	// The ptrace stop is reached by `raise(SIGSTOP)`, so `orig_rax` should
	// still report the underlying signal-delivery syscall number.
	unsigned long orig_rax = peek_user(pid, USER_REG_OFFSET(orig_rax));
	ASSERT(orig_rax == __NR_tgkill || orig_rax == __NR_rt_tgsigqueueinfo);

	// The x86 debug registers should be readable,
	// and should have the expected default values.
	for (int i = 0; i < 8; i++) {
		unsigned long expected = (i == 6) ? 0xffff0ff0UL : 0;
		ASSERT(peek_user(pid, USER_DEBUG_REG_OFFSET(i)) == expected);
	}

	// Poking with invalid values should fail with EIO.
	ASSERT_ERRNO(ptrace(PTRACE_POKEUSER, pid, USER_REG_OFFSET(fs_base),
			    NON_USER_VA),
		     EIO);
	ASSERT_ERRNO(ptrace(PTRACE_POKEUSER, pid, USER_REG_OFFSET(gs_base),
			    NON_USER_VA),
		     EIO);
	ASSERT_SUCC(ptrace(PTRACE_POKEUSER, pid, USER_REG_OFFSET(cs), regs.cs));
	ASSERT_ERRNO(ptrace(PTRACE_POKEUSER, pid, USER_REG_OFFSET(cs), 0x1234),
		     EIO);
	ASSERT_ERRNO(ptrace(PTRACE_POKEUSER, pid, USER_REG_OFFSET(ds), 0x1234),
		     EIO);
#ifdef __asterinas__
	ASSERT_ERRNO(ptrace(PTRACE_POKEUSER, pid, USER_REG_OFFSET(rip),
			    NON_USER_VA),
		     EIO);
	ASSERT_ERRNO(ptrace(PTRACE_POKEUSER, pid, USER_REG_OFFSET(rsp),
			    NON_USER_VA),
		     EIO);
#endif

	/// Setting invalid FS base with `arch_prctl` should also fail with `EPERM`.
	ASSERT_ERRNO(syscall(SYS_arch_prctl, ARCH_SET_FS, NON_USER_VA), EPERM);

	// Peeking or Poking with unaligned offsets should fail with EIO.
	ASSERT_ERRNO(ptrace(PTRACE_PEEKUSER, pid, 1, 0), EIO);
	ASSERT_ERRNO(ptrace(PTRACE_POKEUSER, pid, 1, 233), EIO);

	// Non-user-writable RFLAGS bits are ignored.
	const uint64_t eflags_off = USER_REG_OFFSET(eflags);
	unsigned long eflags_old = peek_user(pid, eflags_off);
	unsigned long eflags_new = eflags_old ^ RFLAGS_INTERRUPT_FLAG;
	ASSERT_SUCC(ptrace(PTRACE_POKEUSER, pid, eflags_off, eflags_new));
	ASSERT(peek_user(pid, eflags_off) == eflags_old);

	ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
}

FN_TEST(setregs_rejects_invalid)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		ASSERT_SUCC(ptrace(PTRACE_TRACEME, 0, 0, 0));
		ASSERT_SUCC(raise(SIGSTOP));
		exit(0);
	}

	int status = 0;
	ASSERT_RES(waitpid(pid, &status, 0),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);

	struct user_regs_struct regs_before = { 0 };
	struct user_regs_struct regs_bad = { 0 };
	struct user_regs_struct regs_after = { 0 };
	ASSERT_SUCC(ptrace(PTRACE_GETREGS, pid, 0, &regs_before));
	regs_bad = regs_before;
	regs_bad.fs_base = NON_USER_VA;
	ASSERT_ERRNO(ptrace(PTRACE_SETREGS, pid, 0, &regs_bad), EIO);
	ASSERT_SUCC(ptrace(PTRACE_GETREGS, pid, 0, &regs_after));
	ASSERT(memcmp(&regs_before, &regs_after, sizeof(regs_before)) == 0);

	ASSERT_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	ASSERT_RES(waitpid(pid, &status, 0), _ret == pid && WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
}
