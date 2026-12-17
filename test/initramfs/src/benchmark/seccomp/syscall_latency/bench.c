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
    uint64_t install = install_filters(layers, len, parameters);
    double latency = latency_ns(parent);
    printf("%u,%u,%u,%llu,%.3f,%.3f,%u\n", layers, len, parameters,
           (unsigned long long)install, latency, baseline, repeat);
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
  int first = 1 + baseline_only;
  if (argc > first)
    iterations = parse_count(argv[first]);
  if (argc > first + 1)
    warmup = parse_count(argv[first + 1]);
  if (argc > first + 2 || !iterations) {
    fprintf(stderr, "usage: %s [--baseline-only] [iterations [warmup]]\n",
            argv[0]);
    return 1;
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
