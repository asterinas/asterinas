// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include "../../common/test.h"

#include <sched.h>
#include <stdint.h>
#include <sys/auxv.h>
#include <sys/syscall.h>
#include <unistd.h>

enum { THREADS_PER_CPU = 2, MAX_THREADS = 16 };

#ifdef __x86_64__
enum {
	VDSO_GETCPU_SELECTOR = 0x7b,
	VDSO_GETCPU_CPU_BITS = 12,
	VDSO_GETCPU_CPU_MASK = (1U << VDSO_GETCPU_CPU_BITS) - 1,
};
#endif

FN_TEST(getcpu)
{
	struct int_pair {
		unsigned int first;
		unsigned int second;
	};

	struct int_pair cpu = { .first = 0xdeadbeef, .second = 0xbeefdead };
	struct int_pair node = { .first = 0xbeefdead, .second = 0xdeadbeef };
	long num_cpus = sysconf(_SC_NPROCESSORS_ONLN);

	// Test the syscall separately: libc can use the vDSO instead.
	TEST_SUCC(syscall(SYS_getcpu, NULL, NULL));
	TEST_RES(syscall(SYS_getcpu, &cpu, &node),
		 num_cpus > 0 && cpu.first < (unsigned long)num_cpus &&
			 cpu.second == 0xbeefdead && node.first == 0 &&
			 node.second == 0xdeadbeef);
}
END_TEST()

struct cpu_probe {
	unsigned int checked;
	unsigned int errors;
	uint64_t cpus_seen;
};

static void *check_current_cpu(void *arg)
{
	struct cpu_probe *probe = arg;

	// Pin this worker to the CPU observed by the raw syscall before sampling.
	unsigned int pinned_cpu;
	CHECK(syscall(SYS_getcpu, &pinned_cpu, NULL, NULL));
	size_t ncpus = (size_t)pinned_cpu + 1;
	size_t set_size = CPU_ALLOC_SIZE(ncpus);
	cpu_set_t *set = CHECK_WITH(CPU_ALLOC(ncpus), _ret != NULL);
	CPU_ZERO_S(set_size, set);
	CPU_SET_S(pinned_cpu, set_size, set);
	CHECK(sched_setaffinity(0, set_size, set));
	CPU_FREE(set);

	for (int i = 0; i < 512; i++) {
		unsigned int cpu;
		if (syscall(SYS_getcpu, &cpu, NULL, NULL) != 0 ||
		    cpu != pinned_cpu) {
			probe->errors++;
			continue;
		}
		int libc_cpu = sched_getcpu();
#ifdef __x86_64__
		// Check the Linux CPU/node GDT descriptor and LSL's success
		// flag. The lsll register alternative requires a 32-bit operand.
		unsigned int limit = 0;
		unsigned char valid;
		unsigned int selector = VDSO_GETCPU_SELECTOR;
		__asm__ volatile("lsll %2, %0; setz %1"
				 : "+r"(limit), "=qm"(valid)
				 : "rm"(selector)
				 : "cc");
#endif
		probe->checked++;
		if (cpu < 64)
			probe->cpus_seen |= UINT64_C(1) << cpu;
		if (libc_cpu < 0 || (unsigned int)libc_cpu != cpu)
			probe->errors++;
#ifdef __x86_64__
		if (getauxval(AT_SYSINFO_EHDR) != 0 &&
		    (!valid || (limit & VDSO_GETCPU_CPU_MASK) != cpu ||
		     (limit >> VDSO_GETCPU_CPU_BITS) != 0))
			probe->errors++;
#endif
		if ((i & 15) == 0)
			sched_yield();
	}
	return NULL;
}

// Regression for asterinas/asterinas#4223.
FN_TEST(libc_and_vdso_getcpu)
{
	// Start concurrent workers that pin themselves after their initial placement.
	long num_cpus = sysconf(_SC_NPROCESSORS_ONLN);
	int num_threads =
		num_cpus > 0 && num_cpus < MAX_THREADS / THREADS_PER_CPU ?
			num_cpus * THREADS_PER_CPU :
			MAX_THREADS;
	pthread_t threads[MAX_THREADS];
	struct cpu_probe probes[MAX_THREADS] = { 0 };
	unsigned int checked = 0, errors = 0;
	uint64_t cpus_seen = 0;

	for (int i = 0; i < num_threads; i++)
		CHECK_WITH(pthread_create(&threads[i], NULL, check_current_cpu,
					  &probes[i]),
			   _ret == 0);
	for (int i = 0; i < num_threads; i++) {
		CHECK_WITH(pthread_join(threads[i], NULL), _ret == 0);
		checked += probes[i].checked;
		errors += probes[i].errors;
		cpus_seen |= probes[i].cpus_seen;
	}
	fprintf(stderr,
		"getcpu probe: %u stable samples, %u errors, CPU mask %#llx\n",
		checked, errors, (unsigned long long)cpus_seen);
	TEST_RES(checked, _ret > 0);
	TEST_RES(errors, _ret == 0);
}
END_TEST()
