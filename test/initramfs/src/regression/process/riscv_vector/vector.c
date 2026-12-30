// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/syscall.h>
#include <sys/ucontext.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

/*
 * Note that Linux clobbers the vector registers in every system call.
 * So the tests below can only check the vector registers across a point that
 * is not a system call, such as timer preemption or a synchronous exception.
 *
 * Reference: <https://docs.kernel.org/arch/riscv/vector.html>.
 */

// The maximum `vlenb` allowed by the RISC-V specification.
#define MAX_VLENB 8192

#define EXEC_CHILD_ENV "RISCV_VECTOR_EXEC_CHILD"

static int has_vector;
static size_t vlenb;

static uint8_t pattern_a[MAX_VLENB];
static uint8_t pattern_b[MAX_VLENB];
static uint8_t pattern_c[MAX_VLENB];

/*
 * The number of iterations to spin in `spin_with_v1`.
 *
 * Spinning for this long gives timer preemption a chance to happen.
 */
#define SPIN_ITERATIONS (1L << 22)

/*
 * Loads `v1` from `in`, spins for a while, and stores `v1` to `out`.
 *
 * Everything is done in a single `asm` statement, so no compiler-generated or
 * library code can touch `v1` between the load and the store. The vector
 * registers are therefore preserved only if the kernel preserves them when the
 * thread is preempted.
 */
static void spin_with_v1(const uint8_t *in, uint8_t *out)
{
	asm volatile(
		".option push\n"
		".option arch, +v\n"
		"vsetvli t0, x0, e8, m1, ta, ma\n"
		"vle8.v v1, (%[in])\n"
		"mv t1, %[iterations]\n"
		"1:\n"
		"addi t1, t1, -1\n"
		"bnez t1, 1b\n"
		"vsetvli t0, x0, e8, m1, ta, ma\n"
		"vse8.v v1, (%[out])\n"
		".option pop\n"
		:
		: [in] "r"(in), [out] "r"(out), [iterations] "r"(SPIN_ITERATIONS)
		: "t0", "t1", "memory");
}

/*
 * Loads `v1` from `in`, executes `ebreak`, and stores `v1` to `out`.
 *
 * The `ebreak` raises SIGTRAP, whose handler must skip the instruction. As in
 * `spin_with_v1`, the vector registers are preserved only if the kernel
 * preserves them across the signal handler.
 */
static void ebreak_with_v1(const uint8_t *in, uint8_t *out)
{
	asm volatile(
		".option push\n"
		".option arch, +v\n"
		// Keep `ebreak` 4 bytes long, as the SIGTRAP handler assumes.
		".option norvc\n"
		"vsetvli t0, x0, e8, m1, ta, ma\n"
		"vle8.v v1, (%[in])\n"
		"ebreak\n"
		"vsetvli t0, x0, e8, m1, ta, ma\n"
		"vse8.v v1, (%[out])\n"
		".option pop\n"
		:
		: [in] "r"(in), [out] "r"(out)
		: "t0", "memory");
}

static void fill_pattern(uint8_t *buf, uint8_t seed)
{
	for (size_t i = 0; i < vlenb; i++)
		buf[i] = (uint8_t)(seed + i * 13);
}

/*
 * The vector state in the signal frame, which follows the floating-point
 * area (`union __riscv_fp_state`) and the vector extension header.
 *
 * See `struct __riscv_v_ext_state` in Linux's `asm/ptrace.h`.
 */
struct v_ext_state {
	unsigned long vstart;
	unsigned long vl;
	unsigned long vtype;
	unsigned long vcsr;
	unsigned long vlenb;
	void *datap;
};

#define FP_AREA_SIZE 528
#define FIRST_HDR_OFFSET 520
#define RISCV_V_MAGIC 0x53465457

// The minimum size of an alternate signal stack before the V extension.
#define LEGACY_MINSIGSTKSZ 2048
#define GUARD_SIZE 4096
#define GUARD_BYTE 0x5a

static volatile uint32_t frame_hdr_magic;
static volatile uint32_t frame_hdr_size;

static void record_hdr_handler(int sig, siginfo_t *info, void *ucontext)
{
	ucontext_t *uc = ucontext;
	uint8_t *fp_area = (uint8_t *)&uc->uc_mcontext.__fpregs;
	volatile uint32_t *hdr = (uint32_t *)(fp_area + FIRST_HDR_OFFSET);

	(void)sig;
	(void)info;

	frame_hdr_magic = hdr[0];
	frame_hdr_size = hdr[1];
}

// Handles a signal on an alternate signal stack of `size` bytes.
// Returns the number of bytes that are overwritten below the stack,
// or -1 if the stack is rejected.
static long overflow_of_alt_stack(size_t size)
{
	struct sigaction sa = { .sa_sigaction = record_hdr_handler,
				.sa_flags = SA_SIGINFO | SA_ONSTACK };
	uint8_t *buf = CHECK_WITH(malloc(GUARD_SIZE + size), _ret != NULL);
	stack_t stack = { .ss_sp = buf + GUARD_SIZE, .ss_size = size };
	stack_t disabled = { .ss_flags = SS_DISABLE };
	long overflow = 0;

	memset(buf, GUARD_BYTE, GUARD_SIZE);
	if (sigaltstack(&stack, NULL) < 0) {
		free(buf);
		return -1;
	}

	CHECK(sigaction(SIGUSR1, &sa, NULL));
	CHECK(raise(SIGUSR1));
	CHECK(sigaltstack(&disabled, NULL));

	for (size_t i = 0; i < GUARD_SIZE; i++)
		overflow += buf[i] != GUARD_BYTE;
	free(buf);
	return overflow;
}

// This must be the first test, since it requires that no vector instructions
// have been executed. So it cannot check `has_vector`, but it should also pass
// if the V extension is not available.
FN_TEST(signal_frame_omits_unused_vector_state)
{
	TEST_RES(overflow_of_alt_stack(LEGACY_MINSIGSTKSZ), _ret == 0);
	TEST_RES(frame_hdr_magic, _ret == 0);
	TEST_RES(frame_hdr_size, _ret == 0);
}
END_TEST()

static sigjmp_buf sigill_jmp;

static void sigill_handler(int sig)
{
	(void)sig;
	siglongjmp(sigill_jmp, 1);
}

FN_SETUP(detect_vector)
{
	struct sigaction sa = { .sa_handler = sigill_handler };
	struct sigaction old_sa;

	CHECK(sigaction(SIGILL, &sa, &old_sa));
	if (sigsetjmp(sigill_jmp, 1) == 0) {
		asm volatile(".option push\n"
			     ".option arch, +v\n"
			     "csrr %0, vlenb\n"
			     ".option pop\n"
			     : "=r"(vlenb));
		has_vector = 1;
	}
	CHECK(sigaction(SIGILL, &old_sa, NULL));

	if (!has_vector)
		return;
	CHECK_WITH(vlenb, _ret > 0 && _ret <= MAX_VLENB);

	fill_pattern(pattern_a, 0x11);
	fill_pattern(pattern_b, 0x77);
	fill_pattern(pattern_c, 0xc3);
}
END_SETUP()

FN_SETUP(exec_child)
{
	uint8_t v1[MAX_VLENB];

	if (getenv(EXEC_CHILD_ENV) == NULL)
		return;

	// After `execve`, the vector registers of the old program must be gone.
	asm volatile(".option push\n"
		     ".option arch, +v\n"
		     "vsetvli t0, x0, e8, m1, ta, ma\n"
		     "vse8.v v1, (%0)\n"
		     ".option pop\n"
		     :
		     : "r"(v1)
		     : "t0", "memory");
	_exit(memcmp(v1, pattern_a, vlenb) != 0 ? EXIT_SUCCESS : EXIT_FAILURE);
}
END_SETUP()

FN_TEST(vector_add)
{
	SKIP_TEST_IF(!has_vector);

	uint32_t a[4] = { 1, 2, 3, 4 };
	uint32_t b[4] = { 10, 20, 30, 40 };
	uint32_t c[4] = { 0 };

	asm volatile(".option push\n"
		     ".option arch, +v\n"
		     "vsetivli t0, 4, e32, m1, ta, ma\n"
		     "vle32.v v2, (%0)\n"
		     "vle32.v v3, (%1)\n"
		     "vadd.vv v4, v2, v3\n"
		     "vse32.v v4, (%2)\n"
		     ".option pop\n"
		     :
		     : "r"(a), "r"(b), "r"(c)
		     : "t0", "memory");

	TEST_RES(c[0], _ret == 11);
	TEST_RES(c[1], _ret == 22);
	TEST_RES(c[2], _ret == 33);
	TEST_RES(c[3], _ret == 44);
}
END_TEST()

#define SPIN_ROUNDS 16
#define MAX_THREADS 16

static pthread_barrier_t spin_barrier;

// Spins with `v1` set to the pattern generated from `seed`.
// Returns the number of times that `v1` is not preserved.
static long spin_with_pattern(uint8_t seed)
{
	uint8_t pattern[MAX_VLENB];
	uint8_t v1[MAX_VLENB];
	long mismatches = 0;

	fill_pattern(pattern, seed);
	for (int i = 0; i < SPIN_ROUNDS; i++) {
		spin_with_v1(pattern, v1);
		if (memcmp(v1, pattern, vlenb) != 0)
			mismatches++;
	}

	return mismatches;
}

static void *spin_thread(void *arg)
{
	pthread_barrier_wait(&spin_barrier);
	return (void *)spin_with_pattern((uint8_t)(long)arg);
}

FN_TEST(threads_keep_own_vector_registers)
{
	SKIP_TEST_IF(!has_vector);

	// Use more threads than CPUs, so that some threads must be preempted by
	// others on the same CPU.
	long nr_threads = 2 * sysconf(_SC_NPROCESSORS_ONLN);
	if (nr_threads < 2 || nr_threads > MAX_THREADS)
		nr_threads = MAX_THREADS;

	pthread_t threads[MAX_THREADS];
	long total_mismatches = 0;

	TEST_SUCC(pthread_barrier_init(&spin_barrier, NULL, nr_threads));
	for (long i = 0; i < nr_threads; i++)
		TEST_SUCC(pthread_create(&threads[i], NULL, spin_thread,
					 (void *)(i * 31 + 1)));
	for (long i = 0; i < nr_threads; i++) {
		void *mismatches;
		TEST_SUCC(pthread_join(threads[i], &mismatches));
		total_mismatches += (long)mismatches;
	}
	TEST_SUCC(pthread_barrier_destroy(&spin_barrier));

	TEST_RES(total_mismatches, _ret == 0);
}
END_TEST()

FN_TEST(processes_keep_own_vector_registers)
{
	SKIP_TEST_IF(!has_vector);

	int status;

	// The parent and the child spin at the same time with different
	// patterns, so they may be preempted by each other.
	pid_t pid = TEST_SUCC(fork());
	if (pid == 0)
		_exit(spin_with_pattern(0x77) == 0 ? EXIT_SUCCESS :
						     EXIT_FAILURE);

	TEST_RES(spin_with_pattern(0x11), _ret == 0);
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);
}
END_TEST()

FN_TEST(execve_resets_vector_registers)
{
	SKIP_TEST_IF(!has_vector);

	int status;

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		char *const argv[] = { "vector", NULL };
		char *const envp[] = { EXEC_CHILD_ENV "=1", NULL };
		register long a0 asm("a0") = (long)"/proc/self/exe";
		register long a1 asm("a1") = (long)argv;
		register long a2 asm("a2") = (long)envp;
		register long a7 asm("a7") = SYS_execve;

		// Exec with `v1` set to pattern A. This is done in a single `asm`
		// statement, so no other code can change `v1` before `execve`.
		asm volatile(".option push\n"
			     ".option arch, +v\n"
			     "vsetvli t0, x0, e8, m1, ta, ma\n"
			     "vle8.v v1, (%[in])\n"
			     "ecall\n"
			     ".option pop\n"
			     : "+r"(a0)
			     : [in] "r"(pattern_a), "r"(a1), "r"(a2), "r"(a7)
			     : "t0", "memory");
		_exit(EXIT_FAILURE);
	}

	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);
}
END_TEST()

enum handler_mode {
	// Check the signal frame and clobber `v1`.
	MODE_CHECK,
	// Change `v1` in the signal frame.
	MODE_EDIT,
	// Point `datap` to another buffer with a different `v1`.
	MODE_RELOCATE,
	// Remove the vector state from the signal frame and clobber `v1`.
	MODE_REMOVE,
};

static volatile enum handler_mode handler_mode;
static volatile int frame_ok;
static uint8_t relocated_regs[32 * MAX_VLENB] __attribute__((aligned(16)));

static void clobber_v1(const uint8_t *pattern)
{
	asm volatile(".option push\n"
		     ".option arch, +v\n"
		     "vsetvli t0, x0, e8, m1, ta, ma\n"
		     "vle8.v v1, (%0)\n"
		     ".option pop\n"
		     :
		     : "r"(pattern)
		     : "t0", "memory");
}

static void sigtrap_handler(int sig, siginfo_t *info, void *ucontext)
{
	ucontext_t *uc = ucontext;
	uint8_t *fp_area = (uint8_t *)&uc->uc_mcontext.__fpregs;
	volatile uint32_t *hdr = (uint32_t *)(fp_area + FIRST_HDR_OFFSET);
	struct v_ext_state *state =
		(struct v_ext_state *)(fp_area + FP_AREA_SIZE);
	uint8_t *regs = state->datap;

	(void)sig;
	(void)info;

	// Skip the `ebreak`.
	uc->uc_mcontext.__gregs[REG_PC] += 4;

	frame_ok = hdr[0] == RISCV_V_MAGIC &&
		   hdr[1] == 8 + sizeof(*state) + 32 * vlenb &&
		   state->vlenb == vlenb && regs == (uint8_t *)(state + 1) &&
		   memcmp(regs + vlenb, pattern_a, vlenb) == 0;

	// Do not touch an unexpected signal frame.
	switch (frame_ok ? handler_mode : MODE_CHECK) {
	case MODE_CHECK:
		break;
	case MODE_EDIT:
		memcpy(regs + vlenb, pattern_c, vlenb);
		break;
	case MODE_RELOCATE:
		memcpy(relocated_regs, regs, 32 * vlenb);
		memcpy(relocated_regs + vlenb, pattern_c, vlenb);
		state->datap = relocated_regs;
		break;
	case MODE_REMOVE:
		hdr[0] = 0;
		hdr[1] = 0;
		break;
	}

	// Clobber `v1` last, since library functions may use vector registers.
	clobber_v1(pattern_b);
}

FN_TEST(alt_stack_holds_vector_state)
{
	SKIP_TEST_IF(!has_vector);

	size_t min_size = getauxval(AT_MINSIGSTKSZ);

	TEST_RES(min_size, _ret >= FP_AREA_SIZE + 8 +
					   sizeof(struct v_ext_state) +
					   32 * vlenb);

	// From now on, the signal frame contains the vector state.
	clobber_v1(pattern_a);

	// The stack must be large enough for both the signal frame and the
	// signal handler.
	TEST_RES(overflow_of_alt_stack(min_size + 4096), _ret == 0);
	TEST_RES(frame_hdr_magic, _ret == RISCV_V_MAGIC);

	// A stack that cannot hold the signal frame is rejected.
	if (min_size > LEGACY_MINSIGSTKSZ + 16) {
		clobber_v1(pattern_a);
		TEST_ERRNO(overflow_of_alt_stack(LEGACY_MINSIGSTKSZ), ENOMEM);
	}
}
END_TEST()

FN_SETUP(install_sigtrap_handler)
{
	if (!has_vector)
		return;

	struct sigaction sa = { .sa_sigaction = sigtrap_handler,
				.sa_flags = SA_SIGINFO };
	CHECK(sigaction(SIGTRAP, &sa, NULL));
}
END_SETUP()

/*
 * Raises SIGTRAP with `v1` set to pattern A, and stores `v1` to `out` after
 * the signal handler returns.
 */
static void trap_with_v1(enum handler_mode mode, uint8_t *out)
{
	handler_mode = mode;
	frame_ok = 0;
	ebreak_with_v1(pattern_a, out);
}

FN_TEST(signal_frame_saves_vector_state)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	trap_with_v1(MODE_CHECK, v1);
	TEST_RES(frame_ok, _ret);
	// The handler clobbers `v1`, but the original value is restored.
	TEST_RES(memcmp(v1, pattern_a, vlenb), _ret == 0);
}
END_TEST()

FN_TEST(signal_frame_edits_are_restored)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	trap_with_v1(MODE_EDIT, v1);
	TEST_RES(frame_ok, _ret);
	TEST_RES(memcmp(v1, pattern_c, vlenb), _ret == 0);
}
END_TEST()

FN_TEST(signal_frame_relocated_datap_is_followed)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	trap_with_v1(MODE_RELOCATE, v1);
	TEST_RES(frame_ok, _ret);
	TEST_RES(memcmp(v1, pattern_c, vlenb), _ret == 0);
}
END_TEST()

FN_TEST(signal_frame_without_vector_state)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	// Without the vector state in the signal frame, `rt_sigreturn` does not
	// restore the vector registers. They are not specified otherwise, since
	// Linux clobbers them in `rt_sigreturn`, while Asterinas keeps those of
	// the signal handler.
	trap_with_v1(MODE_REMOVE, v1);
	TEST_RES(frame_ok, _ret);
	TEST_RES(memcmp(v1, pattern_a, vlenb), _ret != 0);
}
END_TEST()
