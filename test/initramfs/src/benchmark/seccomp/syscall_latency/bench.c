// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include "../filter.h"
#include <limits.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/wait.h>

#define REPEATS 5

static unsigned iterations = 100000;
static unsigned warmup = 10000;
static int cache_sweep;

static void run_calls(unsigned count, pid_t parent) {
  for (unsigned i = 0; i < count; ++i) {
    if (get_parent(0) != parent) {
      fputs("getppid returned an unexpected value\n", stderr);
      exit(1);
    }
  }
}

static double latency_ns(pid_t parent) {
  run_calls(warmup, parent);
  uint64_t start = now_ns();
  run_calls(iterations, parent);
  uint64_t end = now_ns();
  if (end <= start) {
    fputs("no elapsed time, increase the iteration count\n", stderr);
    exit(1);
  }
  return (double)(end - start) / iterations;
}

// Alternate the two rules. Only write needs its first argument and only
// unlink is unconditionally denied. Every layer allows getppid by number.
static uint64_t install_selective(unsigned layers) {
#ifdef SYS_unlink
  const int unlink_nr = SYS_unlink;
#else
  const int unlink_nr = SYS_unlinkat;
#endif
  struct sock_filter check_fd[] = {
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_write, 0, 3),
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS,
               offsetof(struct seccomp_data, args[0])),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, UINT32_MAX, 0, 1),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EACCES),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
  struct sock_filter deny_unlink[] = {
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, unlink_nr, 0, 1),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
  struct sock_fprog filters[] = {
      {.len = sizeof(check_fd) / sizeof(*check_fd), .filter = check_fd},
      {.len = sizeof(deny_unlink) / sizeof(*deny_unlink),
       .filter = deny_unlink},
  };
  uint64_t start = now_ns();
  for (unsigned i = 0; i < layers; ++i) {
    if (syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0, &filters[i % 2]))
      fail("seccomp");
  }
  uint64_t elapsed = now_ns() - start;

  // Probe both outcomes of the FD check and the deny rule outside timing.
  if (syscall(SYS_write, STDOUT_FILENO, "", 0UL) != 0 ||
      syscall(SYS_write, -1L, "", 0UL) != -1 || errno != EACCES ||
      (layers >= 2 &&
       (syscall(unlink_nr, 0UL, 0UL, 0UL) != -1 || errno != EPERM))) {
    fputs("selective filter returned an unexpected result\n", stderr);
    exit(1);
  }
  return elapsed;
}

// Filters cannot be removed. Each child measures its own baseline first.
static void sample(unsigned layers, unsigned len, unsigned parameters,
                   unsigned repeat) {
  pid_t parent = getpid();
  pid_t pid = fork();
  if (pid < 0)
    fail("fork");
  if (!pid) {
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))
      fail("PR_SET_NO_NEW_PRIVS");
    double baseline = latency_ns(parent);
    uint64_t install = cache_sweep && !parameters
                           ? install_selective(layers)
                           : install_filters(layers, len, parameters);
    double latency = latency_ns(parent);
    if (cache_sweep)
      printf("%u,%s,", layers, parameters ? "arg64" : "selective");
    else
      printf("%u,%u,%u,", layers, len, parameters);
    printf("%llu,%.3f,%.3f,%u\n", (unsigned long long)install, latency,
           baseline, repeat);
    exit(0);
  }
  int status;
  if (waitpid(pid, &status, 0) != pid)
    fail("waitpid");
  if (!WIFEXITED(status) || WEXITSTATUS(status)) {
    fprintf(stderr, "failed sample: layers=%u len=%u parameters=%u repeat=%u\n",
            layers, len, parameters, repeat);
    exit(1);
  }
}

static unsigned parse_count(const char *arg) {
  char *end;
  errno = 0;
  unsigned long value = strtoul(arg, &end, 10);
  if (*arg < '0' || *arg > '9' || *end || errno || value > UINT_MAX) {
    fprintf(stderr, "invalid count: %s\n", arg);
    exit(1);
  }
  return value;
}

int main(int argc, char **argv) {
  int baseline_only = argc > 1 && !strcmp(argv[1], "--baseline-only");
  cache_sweep = argc > 1 && !strcmp(argv[1], "--allow-cache");
  int first = 1 + (baseline_only || cache_sweep);
  if (argc > first)
    iterations = parse_count(argv[first]);
  if (argc > first + 1)
    warmup = parse_count(argv[first + 1]);
  if (argc > first + 2 || !iterations) {
    fprintf(stderr,
            "usage: %s [--baseline-only | --allow-cache] "
            "[iterations [warmup]]\n",
            argv[0]);
    return 1;
  }

  if (cache_sweep) {
    puts("layers,policy,install_ns,syscall_ns,baseline_ns,repeat");
    fflush(stdout);
    const unsigned depths[] = {1, 2, 4, 16};
    for (unsigned repeat = 1; repeat <= REPEATS; ++repeat) {
      for (size_t i = 0; i < sizeof(depths) / sizeof(*depths); ++i) {
        sample(depths[i], 0, 0, repeat);
        sample(depths[i], 64, 1, repeat);
      }
    }
    return 0;
  }

  puts("layers,instructions,parameter_policy,install_ns,syscall_ns,baseline_ns,"
       "repeat");
  fflush(stdout);
  const unsigned lengths[] = {4, 64, 512};
  const unsigned depths[] = {1, 4, 16};
  for (unsigned repeat = 1; repeat <= REPEATS; ++repeat) {
    // Two unfiltered batches expose drift and work on pre-seccomp kernels.
    sample(0, 0, 0, repeat);
    if (baseline_only)
      continue;
    sample(1, 1, 0, repeat);
    for (size_t i = 0; i < sizeof(lengths) / sizeof(*lengths); ++i) {
      for (size_t j = 0; j < sizeof(depths) / sizeof(*depths); ++j) {
        sample(depths[j], lengths[i], 0, repeat);
        sample(depths[j], lengths[i], 1, repeat);
      }
    }
  }
  return 0;
}
