#!/bin/bash

# SPDX-License-Identifier: MPL-2.0

set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
source "$repo/test/initramfs/src/benchmark/bench_linux_and_aster.sh"

# Record the arguments after Make and the shell have expanded them.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
cat > cargo <<'EOF'
#!/bin/bash
printf '%s\n' "$@" > "$work/$2"
EOF
chmod +x cargo
export work PATH="$work:$PATH"

run_kernel() {
    make -C "$repo" --no-print-directory -o initramfs -o rootfs -o unused run_kernel \
        CARGO_OSDK=unused LINUX_KERNEL=unused KVM_AVAILABLE=yes "$@"
}

run_kernel RUN_LINUX_INSTEAD=1 BENCHMARK=none CONSOLE=ttyS0 CMDLINE="root=/dev/vda rw"
grep -Fx -- '--kcmd-args=console=ttyS0' run-prebuilt
grep -Fx -- '--kcmd-args=root=/dev/vda' run-prebuilt
grep -Fx -- '--kcmd-args=rw' run-prebuilt

BENCHMARK_VIRTIOFSD_DIR=/tmp/stale run_kernel VIRTIOFS=on VIRTIOFS_WORK_DIR="$work/virtiofs"
grep -Fx -- "--qemu-with-daemon=./tools/run_virtiofsd.sh --cache-mode auto --work-dir $work/virtiofs" run

for option in INITRAMFS=off NETDEV=none; do
    if run_kernel RUN_LINUX_INSTEAD=1 BENCHMARK=test/sample "$option" 2> error; then
        exit 1
    fi
    grep -F "Linux benchmarks require ${option%=*}=" error
done
for scheme in bench-linux bench-linux-tdx; do
    if NETDEV=none "$repo/tools/qemu_args.sh" "$scheme" > args 2> error; then
        exit 1
    fi
    grep -F "Linux benchmarks require NETDEV=" error
    [[ ! -s args ]]
done

# Keep the driver's guest selection, but skip disk preparation and workload collection.
prepare_linux_guest() { :; }
run_guest() {
    shift 3
    run_kernel "$@"
}

check_schemes() (
    local platform=$1 config=$2
    shift 2
    rm -f run run-prebuilt
    export SCHEME=microvm INTEL_TDX=1 CMDLINE=debug INITRAMFS=off
    ASTER_OUTPUT=/dev/null LINUX_OUTPUT=/dev/null run_benchmark test/sample "$platform" guest_only "$config"
    awk '/^--scheme$/ {getline; print FILENAME, $0}' run run-prebuilt > schemes
    diff -u <(printf '%s\n' "$@") schemes
    grep -q '^--initramfs=' run
    grep -q '^--initramfs=' run-prebuilt
    grep -Fx -- '--kcmd-args=console=ttyS0' run-prebuilt
    if grep -Fx -- '--kcmd-args=debug' run-prebuilt; then exit 1; fi
)

check_schemes x86-64 '' 'run iommu' 'run-prebuilt bench-linux'
check_schemes tdx '' 'run tdx' 'run-prebuilt bench-linux-tdx'
check_schemes x86-64 aster_scheme=null 'run-prebuilt bench-linux'

wait_for_file() {
    local i
    for ((i = 0; i < 200; i++)); do
        [[ ! -f "$1" ]] || return 0
        sleep 0.01
    done
    return 1
}

# Make the leader fail between the liveness check and the group signal.
# Its worker keeps the group alive, so the signal still succeeds.
check_leader_failure() (
    env --default-signal=HUP setsid bash -c '
        (trap "touch worker-stopped; exit" HUP; touch worker-ready; sleep 8) &
        for ((i = 0; i < 400; i++)); do
            [[ ! -f fail ]] || exit 2
            sleep 0.01
        done
        exit 1
    ' &
    pid=$!
    wait_for_file worker-ready
    kill() {
        if [[ "$1" == -HUP && "$2" == -- ]]; then
            touch fail
            while builtin kill -0 "$pid" 2>/dev/null; do sleep 0.01; done
        fi
        builtin kill "$@"
    }
    rc=0
    stop_job "$pid" HUP || rc=$?
    [[ $rc == 2 ]]
    wait_for_file worker-stopped
)
check_leader_failure

# Exercise the driver's EXIT trap under errexit with a real Make process.
cat > Makefile <<'EOF'
run_kernel:
	@exec bash guest.sh
EOF
cat > guest.sh <<'EOF'
trap 'touch guest-stopped; exit 13' HUP
echo 'The VM is ready for the benchmark.'
sleep 12
EOF
run_job() {
    local mode=$1 expected=$2 rc=0
    timeout -k 1s 8s bash -eu -s -- "$repo" "$mode" <<'EOF' || rc=$?
source "$1/test/initramfs/src/benchmark/bench_linux_and_aster.sh"
BENCHMARK_ROOT=$work
work_dir=$(mktemp -d)
guest_pid="" host_pid="" BENCH_LINUX_VIRTIOFSD_PID=""
trap 'echo "$guest_pid:$host_pid" > pids; cleanup' EXIT
trap 'exit 143' TERM
trap '' HUP
if [[ "$2" == host_guest ]]; then
    trap '' TERM
fi
run_guest . "$2" "$work_dir/result.txt"
EOF
    [[ $rc == "$expected" ]]
}

echo 'exit 0' > host.sh
run_job host_guest 0
[[ -f guest-stopped && $(cat pids) == : ]]

# The host must not inherit an ignored SIGTERM. After a failed wait -n,
# only the still-running guest belongs to cleanup.
rm guest-stopped
echo 'kill -TERM "$$"' > host.sh
run_job host_guest 143
grep -Eq '^[0-9]+:$' pids
[[ -f guest-stopped ]]

# If the guest fails first, cleanup must stop only the host.
mkfifo client-ready
cat > guest.sh <<'EOF'
echo 'The VM is ready for the benchmark.'
read -r _ < client-ready
exit 2
EOF
echo 'echo ready > client-ready; exec sleep 12' > host.sh
run_job host_guest 2
grep -Eq '^:[0-9]+$' pids

echo 'exit 2' > guest.sh
run_job guest_only 2
[[ $(cat pids) == : ]]

# Interrupt the driver before the new session exists. Even a child that
# ignores the direct SIGHUP must be reaped before cleanup returns.
cat > setsid <<'EOF'
#!/bin/bash
trap '' HUP
echo $$ > starting
kill -TERM "$PPID"
exec sleep 12
EOF
chmod +x setsid
run_job guest_only 143
[[ -s starting ]]
if kill -0 "$(cat starting)" 2>/dev/null; then exit 1; fi
