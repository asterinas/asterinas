// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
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
