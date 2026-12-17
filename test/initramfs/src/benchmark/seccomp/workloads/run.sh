#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -eu

launcher=/benchmark/bin/seccomp-workloads
case "${1:-filter}" in
    filter|plain)
        [ "$#" -le 1 ] || exit 2
        exec "$launcher" "${1:-filter}"
        ;;
    --suite)
        # The launcher re-execs this script after setting no_new_privs and
        # installing the filter, if requested.
        [ "$#" -eq 2 ] || exit 2
        mode=$2
        ;;
    *)
        echo "Usage: $0 [filter|plain]" >&2
        exit 2
        ;;
esac

echo "BEGIN workload suite $mode"
"$launcher" "verify-$mode"
for name in lmbench/process_getppid_lat lmbench/vfs_read_lat lmbench/pipe_lat \
    lmbench/process_fork_lat sqlite/ramfs_benchmarks
do
    echo "BEGIN workload $name"
    /bin/sh "/benchmark/$name/run.sh"
    echo "PASS workload $name"
done
"$launcher" "verify-$mode"
echo "PASS workload suite $mode"
