# Hardware counting tests

## Guest setup

Run the host commands in the Asterinas development container on an x86-64 host with KVM and hardware PMU access.
From the Asterinas checkout, create the test disks before preparing the external tools.

```sh
make -C test/initramfs data-disk-images
```

To run the matrix, Vince tests, or regressions, start an interactive guest after preparing any required binaries.
The QEMU override uses the host CPU model and exposes its PMU.
The regression initramfs supplies the Asterinas workload, scripts, and regression tests at `/test/io/perf_event_open`.
The guest mounts `test/initramfs/build/ext2.img` at `/ext2`.

```sh
make --eval='run_kernel: CARGO_OSDK_BUILD_ARGS += --qemu-args="-cpu host,pmu=on,-x2apic"' \
    run_kernel ENABLE_REGRESSION_TEST=true SMP=2
```

## Linux `perf stat` matrix

The regression matrix checks per-thread hardware counting with stock Linux `perf stat`.
The workload alternates user-space arithmetic and `gettid` syscalls so that both privilege levels have work to count.

On the host, obtain `perf` from the Nixpkgs revision pinned by this checkout.
Copy its Nix store dependencies to the test disk while the guest is stopped.

```sh
perf_package=$(nix-build --no-out-link -E '(import ./distro/nixpkgs.nix {}).perf')
disk_mount=$(mktemp -d)
mount -o loop test/initramfs/build/ext2.img "$disk_mount"
install -d "$disk_mount/linux-perf/bin" "$disk_mount/linux-perf/store"
nix-store --query --requisites "$perf_package" | while IFS= read -r store_path; do
    cp -a "$store_path" "$disk_mount/linux-perf/store/"
done
ln -sfn "$perf_package/bin/perf" "$disk_mount/linux-perf/bin/perf"
umount "$disk_mount"
rmdir "$disk_mount"
```

Start the guest as shown above.
From its root shell, copy the missing Nix store paths to `/nix/store` so that `perf` can find its loader and libraries.
The matrix needs `CAP_PERFMON` or `CAP_SYS_ADMIN` in the initial user namespace because `perf stat` measures the workload in a separate process.

```sh
for store_path in /ext2/linux-perf/store/*; do
    if [ ! -e "/nix/store/${store_path##*/}" ]; then
        cp -a "$store_path" /nix/store/
    fi
done
export PATH="/ext2/linux-perf/bin:$PATH"
perf version
cd /test/io/perf_event_open
sh ./perf_stat_matrix.sh ./stat_workload /tmp/perf-stat-matrix
```

Use a new results directory for each run.
For each event type, the script selects no event, user only (`:u`), kernel only (`:k`), or both (no suffix).
It skips the empty selection and runs the 15 remaining combinations ten times each with `perf stat --no-inherit`.
Each run must complete the workload and report a positive count and valid timing fields for each event.
The median combined-scope instruction count must exceed both individual medians
and be within 15% of their sum.

A successful run ends with `PASS: 15 cases, 150 perf stat runs`.
Use `cases.csv` to identify each combination and `counts.csv` to inspect the 240 event counts and their timing fields.
The results directory also contains raw per-round CSV output and `environment.txt` with the guest and `perf` versions.

## LTP instruction counting test

LTP's `perf_event_open01` checks that a hardware instruction event can be opened, reset, enabled, disabled, and read through the Linux syscall ABI.

The repository's conformance runner packages LTP 20260529 and selects `perf_event_open01` from the [LTP test list](../../../conformance/ltp/testcases/all.txt).
Run the selected case from the Asterinas checkout with the host PMU exposed to the guest.

```sh
make --eval='run_kernel: CARGO_OSDK_BUILD_ARGS += --qemu-args="-cpu host,pmu=on,-x2apic"' \
    run_kernel AUTO_TEST=conformance CONFORMANCE_TEST_SUITE=ltp \
    CONFORMANCE_TEST_SELECTOR=perf_event_open01 SMP=2
```

Check `qemu.log` for `TPASS` on `PERF_COUNT_HW_INSTRUCTIONS`.
The `TCONF` status indicates that LTP skipped a subtest for an unavailable event type.

## Vince Weaver's counting tests

Run three unmodified tests from Vince Weaver's `perf_event_tests` in a PMU-enabled x86-64 Asterinas guest.
`instructions` checks workloads with known instruction counts, and `cycles` checks cycle counts during sleep and computation.
`ioctl_7_id` checks that `ioctl` and `read` report the same event ID.

From a writable directory outside the Asterinas checkout, fetch the [tested upstream revision](https://github.com/deater/perf_event_tests/tree/a0d5156c81f348107329955c4490dc362de77ddb) and build three static binaries.

```sh
vince_src="$PWD/perf_event_tests"
git clone https://github.com/deater/perf_event_tests.git "$vince_src"
git -C "$vince_src" checkout --detach a0d5156c81f348107329955c4490dc362de77ddb
make -C "$vince_src/lib"
make -C "$vince_src/tests/generalized_events" LDFLAGS=-static instructions cycles
make -C "$vince_src/tests/ioctl" LDFLAGS=-static ioctl_7_id
```

In the same shell, switch to the Asterinas checkout.
Copy the three upstream binaries into the ext2 test disk while the guest is stopped.

```sh
disk_mount=$(mktemp -d)
mount -o loop test/initramfs/build/ext2.img "$disk_mount"
install -d "$disk_mount/vince"
install -m 755 "$vince_src/tests/generalized_events/instructions" \
    "$vince_src/tests/generalized_events/cycles" \
    "$vince_src/tests/ioctl/ioctl_7_id" "$disk_mount/vince/"
umount "$disk_mount"
rmdir "$disk_mount"
```

Start the guest as shown in [Guest setup](#guest-setup).
From its root shell, run the wrapper with the directory containing the three binaries.

```sh
cd /test/io/perf_event_open
sh ./run_vince_perf_event_tests.sh /ext2/vince
```

The wrapper runs each binary in the guest, where its Linux ABI calls are handled by Asterinas.
Each binary must exit successfully and print a line ending in ` PASSED`.
The wrapper reports `PASS` only when all three tests pass.

## Cross-process counting and credentials

Run the credential regression from the root shell of the guest built with regression tests in [Guest setup](#guest-setup).

```sh
/test/io/perf_event_open/credential_counting
```

The first case checks that a privileged observer's instruction count keeps increasing after the target changes capabilities, UID, and GID and calls `execve`.
The second case checks that an unprivileged observer can count its own user instructions at `perf_event_paranoid=2`, while opening a cross-process event and using an inherited cross-process descriptor both fail with `EACCES`.
Both case summaries must report `0 tests failed`.

## Counter reuse after close

Run `/test/io/perf_event_open/counter_reuse` as root in the guest.
The test opens and immediately closes 500 events, alternating instructions and cycles.
Every open must succeed, even when the two event types share a single hardware counter.
With multiple counters, the test can pass even if release is delayed until the next timer tick.

## Counter arithmetic kernel tests

Run `make ktest` from the Asterinas checkout to exercise the kernel tests, including the two tests in [`observation.rs`](../../../../../../kernel/core/src/events/perf/observation.rs).

One test checks that the accumulated count handles hardware counter wraparound and detects overflow of the software total.
The other checks the sampling deadline for different counter widths and rejects a backward timestamp or a gap long enough to lose a full counter cycle.

## Passed validation cases

The following cases passed in an x86-64 AMD KVM guest with two vCPUs.

| Test | Result |
| --- | --- |
| [LTP `perf_event_open01`](https://github.com/linux-test-project/ltp/blob/20260529/testcases/kernel/syscalls/perf_event_open/perf_event_open01.c) (20260529) | The hardware instruction-counting subtest reported `TPASS`. |
| Vince Weaver's `perf_event_tests` (`a0d5156c`) | `instructions`, `cycles`, and `ioctl_7_id` passed. |
| Stock Linux `perf stat` (7.1.4) | All 15 combinations passed in all 10 rounds, yielding 240 valid event counts. |
