// SPDX-License-Identifier: MPL-2.0

// Checks that the kernel preserves the general-purpose registers of user space
// across system calls, which return to user space with `sysretq`,
// and across interrupts and signal handlers, which return with `iretq`.

#define _GNU_SOURCE
#include <signal.h>
#include <sys/syscall.h>
#include <sys/time.h>

#include "../../common/test.h"

// The general-purpose registers except `rsp`, in the order of the arrays below.
#define NR_REGS 15
static const char *const REG_NAMES[NR_REGS] = {
	"rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "r8",
	"r9",  "r10", "r11", "r12", "r13", "r14", "r15",
};
#define RAX_IDX 0
#define RCX_IDX 2
#define R11_IDX 10

// The `syscall` instruction itself overwrites `rcx` and `r11`,
// and `rax` holds the system call number and then its return value.
#define SYSCALL_CLOBBERED_REGS \
	((1u << RAX_IDX) | (1u << RCX_IDX) | (1u << R11_IDX))

// The values that the assembly functions below load into the registers.
__attribute__((visibility("hidden"))) unsigned long regs_before[NR_REGS];
// The values that the assembly functions below find in the registers afterward.
__attribute__((visibility("hidden"))) unsigned long regs_after[NR_REGS];

// The number of signals that `count_signal` has handled.
__attribute__((visibility("hidden"))) volatile unsigned long nr_signals;
// `spin_with_regs` stops once `count_signal` has handled this many signals.
#define MIN_SIGNALS 20
__attribute__((visibility("hidden"))) volatile int stop_spinning;
// The number of iterations of the loop in `spin_with_regs`.
__attribute__((visibility("hidden"))) unsigned long nr_spins;

// void syscall_with_regs(long nr);
//
// Loads `regs_before` into the registers, except that `rax` holds `nr`,
// executes the system call, and stores the registers to `regs_after`.
//
// void spin_with_regs(void);
//
// Loads `regs_before` into the registers, resets `nr_signals` and `stop_spinning`,
// spins until `stop_spinning` is set, and stores the registers to `regs_after`.
// Since the counters are reset after the registers are loaded,
// all `MIN_SIGNALS` signals occur while the registers hold `regs_before`.
// The loop uses no register,
// so every register must keep its value
// across the interrupts and signal handlers that occur meanwhile.
void syscall_with_regs(long nr);
void spin_with_regs(void);
asm(".macro LOAD_REGS_BEFORE\n"
    "mov regs_before+0*8(%rip), %rax\n"
    "mov regs_before+1*8(%rip), %rbx\n"
    "mov regs_before+2*8(%rip), %rcx\n"
    "mov regs_before+3*8(%rip), %rdx\n"
    "mov regs_before+4*8(%rip), %rsi\n"
    "mov regs_before+5*8(%rip), %rdi\n"
    "mov regs_before+6*8(%rip), %rbp\n"
    "mov regs_before+7*8(%rip), %r8\n"
    "mov regs_before+8*8(%rip), %r9\n"
    "mov regs_before+9*8(%rip), %r10\n"
    "mov regs_before+10*8(%rip), %r11\n"
    "mov regs_before+11*8(%rip), %r12\n"
    "mov regs_before+12*8(%rip), %r13\n"
    "mov regs_before+13*8(%rip), %r14\n"
    "mov regs_before+14*8(%rip), %r15\n"
    ".endm\n"

    ".macro STORE_REGS_AFTER\n"
    "mov %rax, regs_after+0*8(%rip)\n"
    "mov %rbx, regs_after+1*8(%rip)\n"
    "mov %rcx, regs_after+2*8(%rip)\n"
    "mov %rdx, regs_after+3*8(%rip)\n"
    "mov %rsi, regs_after+4*8(%rip)\n"
    "mov %rdi, regs_after+5*8(%rip)\n"
    "mov %rbp, regs_after+6*8(%rip)\n"
    "mov %r8, regs_after+7*8(%rip)\n"
    "mov %r9, regs_after+8*8(%rip)\n"
    "mov %r10, regs_after+9*8(%rip)\n"
    "mov %r11, regs_after+10*8(%rip)\n"
    "mov %r12, regs_after+11*8(%rip)\n"
    "mov %r13, regs_after+12*8(%rip)\n"
    "mov %r14, regs_after+13*8(%rip)\n"
    "mov %r15, regs_after+14*8(%rip)\n"
    ".endm\n"

    ".pushsection .text\n"

    ".type syscall_with_regs, @function\n"
    "syscall_with_regs:\n"
    "push %rbx\n"
    "push %rbp\n"
    "push %r12\n"
    "push %r13\n"
    "push %r14\n"
    "push %r15\n"
    "push %rdi\n"
    "LOAD_REGS_BEFORE\n"
    "mov (%rsp), %rax\n"
    "syscall\n"
    "STORE_REGS_AFTER\n"
    "add $8, %rsp\n"
    "pop %r15\n"
    "pop %r14\n"
    "pop %r13\n"
    "pop %r12\n"
    "pop %rbp\n"
    "pop %rbx\n"
    "ret\n"
    ".size syscall_with_regs, .-syscall_with_regs\n"

    ".type spin_with_regs, @function\n"
    "spin_with_regs:\n"
    "push %rbx\n"
    "push %rbp\n"
    "push %r12\n"
    "push %r13\n"
    "push %r14\n"
    "push %r15\n"
    "LOAD_REGS_BEFORE\n"
    // Reset `nr_signals` first. Otherwise, a signal between the two stores
    // could set `stop_spinning` because of the signals counted before.
    "movq $0, nr_signals(%rip)\n"
    "movl $0, stop_spinning(%rip)\n"
    "1:\n"
    // Give up after 2^31 iterations (a few seconds) if no signal comes.
    "incq nr_spins(%rip)\n"
    "cmpq $0x7fffffff, nr_spins(%rip)\n"
    "jae 2f\n"
    "cmpl $0, stop_spinning(%rip)\n"
    "je 1b\n"
    "2:\n"
    "STORE_REGS_AFTER\n"
    "pop %r15\n"
    "pop %r14\n"
    "pop %r13\n"
    "pop %r12\n"
    "pop %rbp\n"
    "pop %rbx\n"
    "ret\n"
    ".size spin_with_regs, .-spin_with_regs\n"

    ".popsection\n");

static void fill_regs_before(unsigned long seed)
{
	for (int i = 0; i < NR_REGS; i++)
		regs_before[i] = seed * (i + 1);
}

// Returns the number of registers that changed, ignoring those in `ignored`.
static int nr_changed_regs(unsigned int ignored)
{
	int nr_changed = 0;

	for (int i = 0; i < NR_REGS; i++) {
		if ((ignored & (1u << i)) || regs_after[i] == regs_before[i])
			continue;

		fprintf(stderr, "%s changed from %#lx to %#lx\n", REG_NAMES[i],
			regs_before[i], regs_after[i]);
		nr_changed++;
	}

	return nr_changed;
}

FN_TEST(regs_preserved_across_syscalls)
{
	pid_t ppid = getppid();

	fill_regs_before(0x0123456789abcdefUL);
	syscall_with_regs(SYS_getppid);
	TEST_RES(nr_changed_regs(SYSCALL_CLOBBERED_REGS), _ret == 0);
	TEST_RES(regs_after[RAX_IDX], _ret == (unsigned long)ppid);

	// This system call may switch to another task before it returns.
	fill_regs_before(0x13579bdf02468aceUL);
	syscall_with_regs(SYS_sched_yield);
	TEST_RES(nr_changed_regs(SYSCALL_CLOBBERED_REGS), _ret == 0);
	TEST_RES(regs_after[RAX_IDX], _ret == 0);
}
END_TEST()

static void count_signal(int signum)
{
	if (++nr_signals >= MIN_SIGNALS)
		stop_spinning = 1;
}

FN_TEST(regs_preserved_across_interrupts_and_signals)
{
	struct sigaction sa = { .sa_handler = count_signal };
	struct itimerval timer = {
		.it_interval = { .tv_usec = 1000 },
		.it_value = { .tv_usec = 1000 },
	};
	struct itimerval no_timer = {};

	TEST_SUCC(sigemptyset(&sa.sa_mask));
	TEST_SUCC(sigaction(SIGALRM, &sa, NULL));
	TEST_SUCC(setitimer(ITIMER_REAL, &timer, NULL));

	fill_regs_before(0xfedcba9876543210UL);
	spin_with_regs();

	TEST_SUCC(setitimer(ITIMER_REAL, &no_timer, NULL));
	TEST_RES(nr_signals, _ret >= MIN_SIGNALS);
	TEST_RES(nr_changed_regs(0), _ret == 0);
}
END_TEST()
