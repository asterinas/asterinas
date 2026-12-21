#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -eu

# The standalone modes emit their own CSV outside the default CI series.
case "${1:-}" in
    --baseline-only|--allow-cache) exec /benchmark/bin/seccomp-bench "$@" ;;
esac

results=$(mktemp)
trap 'rm -f "$results"' EXIT
/benchmark/bin/seccomp-bench "$@" > "$results"
cat "$results"

# Keep the existing CI series and compare it with the same five children
# before installing their filters.
awk -F, '
    $1 == 1 && $2 == 64 && $3 == 1 {
        if (NF != 7 || $4 !~ /^[0-9]+$/ || $5 !~ /^[0-9]+[.][0-9]+$/ ||
            $6 !~ /^[0-9]+[.][0-9]+$/ || $5 <= 0 || $6 <= 0 ||
            $7 !~ /^[1-5]$/ || seen[$7]++) {
            invalid = 1
            exit
        }
        install += $4
        filtered += $5
        baseline += $6
        count++
    }
    END {
        if (invalid || count != 5) exit 1
        printf "Seccomp baseline ns: %.3f\n", baseline / count
        printf "Seccomp syscall ns: %.3f\n", filtered / count
        printf "Seccomp overhead ns: %.3f\n", (filtered - baseline) / count
        printf "Seccomp overhead pct: %.3f\n", 100 * (filtered - baseline) / baseline
        printf "Seccomp install ns: %.3f\n", install / count
    }' "$results"
