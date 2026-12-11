// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/ucontext.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

// The maximum `vlenb` allowed by the RISC-V specification.
#define MAX_VLENB 8192

#define EXEC_CHILD_ENV "RISCV_VECTOR_EXEC_CHILD"

static int has_vector;
static size_t vlenb;

static uint8_t pattern_a[MAX_VLENB];
static uint8_t pattern_b[MAX_VLENB];
static uint8_t pattern_c[MAX_VLENB];

/*
 * Loads `v1` from `in`, makes a system call, and stores `v1` to `out`.
 *
 * Everything is done in a single `asm` statement, so no compiler-generated or
 * library code can touch `v1` between the load and the store. The vector
 * registers are therefore preserved only if the kernel preserves them.
 */
static long syscall_with_v1(long nr, long arg0, long arg1, long arg2,
			    const uint8_t *in, uint8_t *out)
{
	register long a0 asm("a0") = arg0;
	register long a1 asm("a1") = arg1;
	register long a2 asm("a2") = arg2;
	register long a3 asm("a3") = 0;
	register long a4 asm("a4") = 0;
	register long a7 asm("a7") = nr;

	asm volatile(".option push\n"
		     ".option arch, +v\n"
		     "vsetvli t0, x0, e8, m1, ta, ma\n"
		     "vle8.v v1, (%[in])\n"
		     "ecall\n"
		     "vsetvli t0, x0, e8, m1, ta, ma\n"
		     "vse8.v v1, (%[out])\n"
		     ".option pop\n"
		     : "+r"(a0)
		     : [in] "r"(in), [out] "r"(out), "r"(a1), "r"(a2), "r"(a3),
		       "r"(a4), "r"(a7)
		     : "t0", "memory");

	return a0;
}

static void fill_pattern(uint8_t *buf, uint8_t seed)
{
	for (size_t i = 0; i < vlenb; i++)
		buf[i] = (uint8_t)(seed + i * 13);
}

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
	static const uint8_t zeros[MAX_VLENB];

	if (getenv(EXEC_CHILD_ENV) == NULL)
		return;

	// After `execve`, the vector registers must be reset.
	asm volatile(".option push\n"
		     ".option arch, +v\n"
		     "vsetvli t0, x0, e8, m1, ta, ma\n"
		     "vse8.v v1, (%0)\n"
		     ".option pop\n"
		     :
		     : "r"(v1)
		     : "t0", "memory");
	_exit(memcmp(v1, zeros, vlenb) == 0 ? EXIT_SUCCESS : EXIT_FAILURE);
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

#define YIELD_ROUNDS 2000
#define MAX_THREADS 16

static pthread_barrier_t yield_barrier;

static void *yield_with_pattern(void *arg)
{
	uint8_t pattern[MAX_VLENB];
	uint8_t v1[MAX_VLENB];
	long mismatches = 0;

	fill_pattern(pattern, (uint8_t)(long)arg);
	pthread_barrier_wait(&yield_barrier);

	for (int i = 0; i < YIELD_ROUNDS; i++) {
		syscall_with_v1(SYS_sched_yield, 0, 0, 0, pattern, v1);
		if (memcmp(v1, pattern, vlenb) != 0)
			mismatches++;
	}

	return (void *)mismatches;
}

FN_TEST(threads_keep_own_vector_registers)
{
	SKIP_TEST_IF(!has_vector);

	// Use more threads than CPUs, so that some threads must switch with each
	// other on the same CPU.
	long nr_threads = 2 * sysconf(_SC_NPROCESSORS_ONLN);
	if (nr_threads < 2 || nr_threads > MAX_THREADS)
		nr_threads = MAX_THREADS;

	pthread_t threads[MAX_THREADS];
	long total_mismatches = 0;

	TEST_SUCC(pthread_barrier_init(&yield_barrier, NULL, nr_threads));
	for (long i = 0; i < nr_threads; i++)
		TEST_SUCC(pthread_create(&threads[i], NULL, yield_with_pattern,
					 (void *)(i * 31 + 1)));
	for (long i = 0; i < nr_threads; i++) {
		void *mismatches;
		TEST_SUCC(pthread_join(threads[i], &mismatches));
		total_mismatches += (long)mismatches;
	}
	TEST_SUCC(pthread_barrier_destroy(&yield_barrier));

	TEST_RES(total_mismatches, _ret == 0);
}
END_TEST()

FN_TEST(fork_isolates_vector_registers)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];
	int status;

	// Fork with `v1` set to pattern A.
	long pid = syscall_with_v1(SYS_clone, SIGCHLD, 0, 0, pattern_a, v1);
	if (pid == 0) {
		// The child inherits pattern A.
		if (memcmp(v1, pattern_a, vlenb) != 0)
			_exit(EXIT_FAILURE);

		// The child changes `v1` to pattern B and keeps it across yields.
		for (int i = 0; i < YIELD_ROUNDS; i++) {
			syscall_with_v1(SYS_sched_yield, 0, 0, 0, pattern_b,
					v1);
			if (memcmp(v1, pattern_b, vlenb) != 0)
				_exit(EXIT_FAILURE);
		}
		_exit(EXIT_SUCCESS);
	}
	TEST_RES(pid, _ret > 0);
	TEST_RES(memcmp(v1, pattern_a, vlenb), _ret == 0);

	// The parent keeps pattern A while waiting for the child.
	TEST_RES(syscall_with_v1(SYS_wait4, pid, (long)&status, 0, pattern_a,
				 v1),
		 _ret == pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);
	TEST_RES(memcmp(v1, pattern_a, vlenb), _ret == 0);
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
		uint8_t v1[MAX_VLENB];

		// Exec with `v1` set to pattern A.
		syscall_with_v1(SYS_execve, (long)"/proc/self/exe", (long)argv,
				(long)envp, pattern_a, v1);
		_exit(EXIT_FAILURE);
	}

	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == EXIT_SUCCESS);
}
END_TEST()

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

static void vector_signal_handler(int sig, siginfo_t *info, void *ucontext)
{
	ucontext_t *uc = ucontext;
	uint8_t *fp_area = (uint8_t *)&uc->uc_mcontext.__fpregs;
	volatile uint32_t *hdr = (uint32_t *)(fp_area + FIRST_HDR_OFFSET);
	struct v_ext_state *state =
		(struct v_ext_state *)(fp_area + FP_AREA_SIZE);
	uint8_t *regs = state->datap;

	(void)sig;
	(void)info;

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

FN_SETUP(install_vector_signal_handler)
{
	if (!has_vector)
		return;

	struct sigaction sa = { .sa_sigaction = vector_signal_handler,
				.sa_flags = SA_SIGINFO };
	CHECK(sigaction(SIGUSR1, &sa, NULL));
}
END_SETUP()

/*
 * Sends SIGUSR1 to the current process with `v1` set to pattern A, and stores
 * `v1` to `out` after the signal handler returns.
 */
static long raise_with_v1(enum handler_mode mode, uint8_t *out)
{
	handler_mode = mode;
	frame_ok = 0;
	return syscall_with_v1(SYS_kill, getpid(), SIGUSR1, 0, pattern_a, out);
}

FN_TEST(signal_frame_saves_vector_state)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	TEST_RES(raise_with_v1(MODE_CHECK, v1), _ret == 0 && frame_ok);
	// The handler clobbers `v1`, but the original value is restored.
	TEST_RES(memcmp(v1, pattern_a, vlenb), _ret == 0);
}
END_TEST()

FN_TEST(signal_frame_edits_are_restored)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	TEST_RES(raise_with_v1(MODE_EDIT, v1), _ret == 0 && frame_ok);
	TEST_RES(memcmp(v1, pattern_c, vlenb), _ret == 0);
}
END_TEST()

FN_TEST(signal_frame_relocated_datap_is_followed)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	TEST_RES(raise_with_v1(MODE_RELOCATE, v1), _ret == 0 && frame_ok);
	TEST_RES(memcmp(v1, pattern_c, vlenb), _ret == 0);
}
END_TEST()

FN_TEST(signal_frame_without_vector_state)
{
	SKIP_TEST_IF(!has_vector);

	uint8_t v1[MAX_VLENB];

	// Without the vector state in the signal frame, the current vector
	// registers (clobbered by the handler) are kept.
	TEST_RES(raise_with_v1(MODE_REMOVE, v1), _ret == 0 && frame_ok);
	TEST_RES(memcmp(v1, pattern_b, vlenb), _ret == 0);
}
END_TEST()
