// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include "../filter.h"
#include <string.h>
#include <sys/prctl.h>

// Check policy inheritance in a new process, outside all timed workloads.
static int verify(int filtered) {
  long result = get_parent(DENIED_ARG);
  if (filtered ? (result == -1 && errno == EACCES) : result > 0)
    return 0;
  fputs("unexpected seccomp state in workload suite\n", stderr);
  return 1;
}

int main(int argc, char **argv) {
  if (argc == 2 && !strcmp(argv[1], "verify-filter"))
    return verify(1);
  if (argc == 2 && !strcmp(argv[1], "verify-plain"))
    return verify(0);
  if (argc != 2 || (strcmp(argv[1], "plain") && strcmp(argv[1], "filter"))) {
    fprintf(stderr, "usage: %s plain|filter\n", argv[0]);
    return 2;
  }

  if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))
    fail("PR_SET_NO_NEW_PRIVS");
  if (!strcmp(argv[1], "filter"))
    install_filters(1, 64, 1);

  execl("/bin/sh", "sh", "/benchmark/seccomp/workloads/run.sh", "--suite",
        argv[1], (char *)NULL);
  fail("exec workload suite");
}
