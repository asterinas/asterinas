// SPDX-License-Identifier: MPL-2.0

#ifndef SECCOMP_BENCH_FILTER_H
#define SECCOMP_BENCH_FILTER_H

#include <errno.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define DENIED_ARG 0x12345678UL

static void fail(const char *operation) {
  perror(operation);
  exit(1);
}

static uint64_t now_ns(void) {
  struct timespec ts;
  if (clock_gettime(CLOCK_MONOTONIC, &ts))
    fail("clock_gettime");
  return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

// getppid ignores its arguments, but the filter sees all six registers.
static long get_parent(unsigned long arg) {
  return syscall(SYS_getppid, arg, 0UL, 0UL, 0UL, 0UL, 0UL);
}

static uint64_t install_filters(unsigned layers, unsigned len,
                                unsigned parameters) {
  if (!layers)
    return 0;

  struct sock_filter *code = calloc(len, sizeof(*code));
  if (!code)
    fail("calloc");
  for (unsigned i = 0; i + 1 < len; ++i)
    code[i] = (struct sock_filter)BPF_STMT(BPF_LD | BPF_IMM, 0);
  if (parameters) {
    code[0] = (struct sock_filter)BPF_STMT(
        BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[0]));
    code[1] = (struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                                           DENIED_ARG, 0, 1);
    code[2] = (struct sock_filter)BPF_STMT(BPF_RET | BPF_K,
                                           SECCOMP_RET_ERRNO | EACCES);
  }
  code[len - 1] =
      (struct sock_filter)BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW);
  struct sock_fprog prog = {.len = len, .filter = code};
  uint64_t start = now_ns();
  for (unsigned i = 0; i < layers; ++i) {
    if (syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0, &prog))
      fail("seccomp");
  }
  uint64_t elapsed = now_ns() - start;
  free(code);

  // Probe the deny branch once, outside both timed regions.
  if (parameters && (get_parent(DENIED_ARG) != -1 || errno != EACCES)) {
    fputs("parameter filter did not return EACCES\n", stderr);
    exit(1);
  }
  return elapsed;
}

#endif
