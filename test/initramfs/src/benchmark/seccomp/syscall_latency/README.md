# Seccomp overhead on `getppid` and application workloads

The syscall benchmark measures two costs separately.

- **Unfiltered calls.** Run the same binary on an older kernel
  and the seccomp branch with `--baseline-only`.
- **Policy evaluation.** Each child times a batch of `getppid` calls,
  installs its filter chain and repeats the batch.
  It records installation time separately.

Run in a fresh guest without inherited filters.
The synthetic policy is for timing only.

## Bitmap allow cache

Use `--allow-cache` to compare a call that every installed rule permits
with one that requires an argument check. See the
[allow cache measurements](allow-cache.md) for installation costs and
`getppid` latency at 1, 2, 4 and 16 layers.

## Fast path retest on x86-64

With seccomp disabled, `2868dfa5a` reduced `getppid` latency
from 140.4 to 112.6 ns relative to its parent `fa0cfc7b6`
(a 19.5% paired reduction).
With the same 64-instruction argument filter, latency fell by 6.3%.
See the [fast path results](fast-path.md) for the 12-round syscall comparison,
the six-round workload study and the paired data.

## Earlier measurements on x86-64

With a single 64-instruction argument filter on Asterinas,
the median paired increase was **51.3 ns per call (+31.1%)**.
The middle half of the boot-level increases fell between 50.2 and 51.9 ns.
Installing that filter took a median of **3.04 µs**.
The same test on Linux added 24.6 ns (+41.7%) and took 24.32 µs to install.
Percentages use each system's own starting latency.

### Unfiltered calls across revisions

Each row compares two builds with no filters installed.
The first row spans the branch, including other changes to syscall dispatch.
The remaining rows compare individual commits with their parents.
These rows use separate boot pairs and should not be added together.

| Revision range | Reference → tested | Before (ns) | After (ns) | Paired Δ (ns) | Δ Q1–Q3 (ns) | Relative Δ |
|---|---|---:|---:|---:|---:|---:|
| Entire branch | `a2f4973be` → `b336ed03f` | 98.4 | 163.2 | +65.0 | 60.5–71.3 | +67.7% |
| Initial filtering support | `a2f4973be` → `d45d7ce1c` | 97.3 | 145.7 | +48.2 | 43.1–49.8 | +50.1% |
| Initial strict mode | `acd8212c8` → `abeff95e3` | 147.4 | 242.3 | +94.2 | 89.3–100.7 | +63.7% |
| Skip redundant CR4 writes | `a8da209b5` → `c4dbc6202` | 242.9 | 160.1 | -83.1 | -84.6 to -78.1 | -34.0% |

With no policy installed, the branch was slower than the pre-seccomp
kernel in all 12 pairs. Omitting any single pair left a median increase
of 63.7–66.4 ns. This comparison cannot isolate a specific lock.

No task entered strict mode.
The first strict-mode implementation wrote CR4 on every user entry and return.
Commit `c4dbc6202` made these writes conditional, saving 83.1 ns per call
in this VM. The current branch includes this optimization.

The static kernel footprint (ELF text, data and BSS reported by `size`)
grew from 5,614,452 to 5,683,708 bytes (+69,256 bytes, +1.23%).
This excludes the initramfs and runtime allocations.

### Filter length and depth

The table shows the median increase in ns per successful call.
The last column measures installation of the **whole chain** in µs.

| Layers | Instructions per layer | Asterinas, allow | Asterinas, check arg | Linux, allow | Linux, check arg | Asterinas install, check arg |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 4 | 11.4 | 11.7 | 22.8 | 24.2 | 2.87 |
| 1 | 64 | 50.8 | 51.3 | 23.7 | 24.6 | 3.04 |
| 1 | 512 | 314.5 | 319.7 | 39.5 | 39.9 | 3.82 |
| 4 | 4 | 19.5 | 17.8 | 78.4 | 82.0 | 4.89 |
| 4 | 64 | 216.8 | 223.1 | 81.4 | 84.6 | 5.63 |
| 4 | 512 | 1256.4 | 1284.0 | 137.9 | 138.4 | 9.77 |
| 16 | 4 | 69.5 | 67.4 | 298.7 | 315.2 | 9.25 |
| 16 | 64 | 885.6 | 896.9 | 298.3 | 302.1 | 17.23 |
| 16 | 512 | 5207.3 | 5308.3 | 579.4 | 582.0 | 61.41 |

On Asterinas, one bare `RET ALLOW` added 10.3 ns.
Repeating the batch without installing anything gave a signed change of −1.1 ns.
The larger cases stress the interpreter with repeated immediate loads.
The argument policy reads the low 32 bits of argument zero on x86-64,
compares them with a sentinel and skips the denial on the timed path.
Lengths count instructions in the program, including the skipped return.
These synthetic checks measure the cost of a short syscall.
They do not predict whole-application slowdown.

### Workload cross-check on Asterinas

These measurements used the same two kernel binaries as the branch comparison.
Times are medians across boots.
The last two columns are the median of each round's relative change.
The branch column compares unfiltered kernels.
The policy column compares the current kernel with and without the filter.

| Workload | Before seccomp | Branch, unfiltered | Branch, 1 × 64 arg | Branch Δ | Policy Δ |
|---|---:|---:|---:|---:|---:|
| lmbench `getppid` (µs) | 0.1171 | 0.1863 | 0.2447 | +59.2% | +31.0% |
| lmbench `read` (µs) | 0.1501 | 0.2089 | 0.2724 | +40.4% | +29.7% |
| Pipe round trip (µs) | 2.4413 | 2.6845 | 2.9913 | +10.2% | +12.2% |
| `fork` and exit (µs) | 130.6135 | 133.6758 | 135.2046 | +1.9% | +0.9% |
| SQLite on ramfs (s) | 64.622 | 69.810 | 73.119 | +7.3% | +4.3% |

SQLite took longer in all 12 rounds for both comparisons.
Its policy increase was 4.3% (Q1–Q3, 2.7–6.6%).
Comparing the filtered branch directly with the pre-seccomp kernel
gave a 13.0% increase (12.4–14.6%).
The fork measurements were less consistent.
The middle half of both percentage changes included zero.

Each of 12 rounds used three fresh boots.
Each of the six possible boot orders appeared twice. Each boot ran the project's lmbench cases
`process_getppid_lat`, `vfs_read_lat`, `pipe_lat` and `process_fork_lat`,
then `sqlite/ramfs_benchmarks` (SQLite 3.48.0, `--size 1000`).
The SQLite value is the sum of its 32 timed steps.

All three configurations shared one initramfs containing both benchmark groups.
A launcher set `PR_SET_NO_NEW_PRIVS` and, for the filtered run only,
called `install_filters(1, 64, 1)` before executing the suite.
The syscall and workload drivers share [the same filter](../filter.h).
A separate process checked the sentinel before and after the suite.
The packaged launcher and the measurement harness run the same five project scripts.

## Microbenchmark method

- Intel Core i9-14900HX, WSL2, QEMU 10.2.1 with KVM,
  `q35,kernel-irqchip=split`, `-cpu host`, 1 vCPU, 8 GiB.
  QEMU was restricted to host logical CPUs 4 and 5 inside WSL2.
- Asterinas `b336ed03f`, Rust `nightly-2026-11-16`, `release-lto`,
  and an identical OSDK-generated dependency lockfile for all seven revisions.
  Linux used the project's 6.16.0 kernel with the benchmark's
  `mitigations=off` setting. Both guests used the same static binary and initramfs.
  Linux booted with an isolated user-mode NIC and a snapshot of the ext2 disk.
  Asterinas booted from an OVMF/GRUB ISO without networking.
- Each comparison used 12 rounds of serial boots.
  The order within each pair alternated between rounds.
  Every boot ran five repeats per case in fresh children.
  Each matrix batch used 10,000 warm-up calls and 100,000 timed calls with
  `CLOCK_MONOTONIC`. The cross-revision runs used 100,000 and 1,000,000 respectively.
- Each child sets `PR_SET_NO_NEW_PRIVS` before either batch.
  The loop checks the returned parent PID.
  For argument filters, an untimed probe must produce `EACCES`.
  Installation includes the consecutive `seccomp` calls and timer overhead.
  Program construction, the probe and warm-up are outside that interval.
- For the policy matrix, compute the difference and percentage per child,
  take each metric's median within a boot, then the median across boots.
  For `--baseline-only`, average the two equal unfiltered batches per child,
  take the boot median and compare matched boots.
  Each column is aggregated independently, so subtracting the two displayed
  medians need not reproduce the median paired change.
  Q1 and Q3 are inclusive quartiles across the 12 boot-level changes.

## Reproduce the microbenchmark

In the project development container, run the existing benchmark entry point
from the repository root and keep its output.

```sh
make run_kernel BENCHMARK=seccomp/syscall_latency SMP=1 MEM=8G \
    RELEASE_LTO=1 ENABLE_KVM=1 NETDEV=none CONSOLE=ttyS0 > feature-01.log 2>&1
```

The project's two-system runner requires TAP and vhost networking and
reformats its scratch ext2 image. Use it in a development container set up for CI.

```sh
bash test/initramfs/src/benchmark/bench_linux_and_aster.sh seccomp/syscall_latency x86-64
```

The numbers above use the direct KVM settings below.

To compare revisions, save the benchmark image outside both
source trees and set `IMAGE` to its absolute path.

```sh
IMAGE=$(mktemp --suffix=.cpio.gz)
cp -L test/initramfs/build/initramfs.cpio.gz "$IMAGE"
```

Build each revision with its own local OSDK from the corresponding checkout.
From that checkout's root, use the same image and command line on both sides.

```sh
OSDK_LOCAL_DEV=1 cargo install --locked --path osdk --root "$PWD/target/bench-tools"
(
    cd kernel
    OSDK_TARGET_ARCH=x86_64 OSTD_TASK_STACK_SIZE_IN_PAGES=8 CONSOLE=ttyS0 \
        ../target/bench-tools/bin/cargo-osdk osdk build --profile release-lto \
        --boot-method=grub-rescue-iso --grub-boot-protocol=multiboot2 \
        --kcmd-args=loglevel=error --kcmd-args=earlycon --kcmd-args=console=ttyS0 \
        --qemu-args="-accel kvm" --initramfs="$IMAGE" \
        --init-args="/benchmark/seccomp/syscall_latency/run.sh --baseline-only 1000000 100000"
)
```

Capture one log per boot. Use `pre-01.log` for the reference and
`disabled-01.log` for the branch, then increment both numbers each round.
Adjust the host CPU list to match the test machine.
The project's x86 debug-exit device returns status 33 on success.

```sh
rc=0
taskset -c 4,5 qemu-system-x86_64 -no-reboot -accel kvm \
    -machine q35,kernel-irqchip=split -smp 1 -m 8G -cpu host \
    -display none -monitor none -serial stdio -nic none \
    -bios /root/ovmf/release/OVMF.fd -boot d \
    -cdrom target/osdk/asterinas-osdk-bin.iso \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -device virtio-rng-pci,disable-legacy=on > disabled-01.log 2>&1 || rc=$?
test "$rc" -eq 33
```

For the full matrix, replace the init arguments with
`/benchmark/common/bench_runner.sh seccomp/syscall_latency asterinas`.
Check that `target/osdk/asterinas-run-base/Cargo.lock` matches across builds.

For the matching Linux run, use the development image's Linux kernel
and the ext2 image created by the project Makefile.
Start in the repository root with the same `$IMAGE`.

```sh
args="console=ttyS0 rdinit=/benchmark/common/bench_runner.sh seccomp/syscall_latency linux"
taskset -c 4,5 qemu-system-x86_64 -no-reboot -accel kvm \
    -machine q35,kernel-irqchip=split -smp 1 -m 8G -cpu host \
    -display none -monitor none -serial stdio \
    -kernel /opt/linux_binary_cache/vmlinuz -initrd "$IMAGE" \
    -drive if=none,format=raw,id=x0,file=test/initramfs/build/ext2.img,snapshot=on \
    -device virtio-blk-pci,drive=x0,disable-legacy=on \
    -netdev user,id=net01,restrict=on -device virtio-net-pci,netdev=net01,disable-legacy=on \
    -append "$args mitigations=off hugepages=0 transparent_hugepage=never quiet" \
    > linux-01.log 2>&1
```

### Summarize the logs

Summarize one complete CSV or console log per boot with Python 3.8 or newer.
Keep each system's logs separate.
Pass the two lists of unfiltered logs in matching round order.

```sh
case_dir=test/initramfs/src/benchmark/seccomp/syscall_latency
python3 -B "$case_dir/test_summarize.py"
python3 "$case_dir/summarize.py" feature-*.log
python3 "$case_dir/summarize.py" linux-*.log
python3 "$case_dir/summarize.py" disabled-*.log --reference pre-*.log
```

For continuity, the guest's `Seccomp syscall ns` CI metric remains
the arithmetic mean of the five filtered samples for one 64-instruction argument filter.
Its `Seccomp overhead pct` line uses the ratio of the two means.
The revised loop checks return values and warms both batches.
Use the same benchmark binary on both sides of a comparison.
The host script computes the paired medians reported here.

## Reproduce the workload comparison

For one filtered run on Asterinas, use the workload entry point.
The initramfs includes the existing lmbench and SQLite groups.

```sh
make run_kernel BENCHMARK=seccomp/workloads SMP=1 MEM=8G \
    RELEASE_LTO=1 ENABLE_KVM=1 NETDEV=none CONSOLE=ttyS0 > filtered-01.log 2>&1
```

For a matched three-way comparison, save a copy of the **workload** initramfs
as `$IMAGE` after the command above. Follow the direct build and QEMU steps
from the microbenchmark section, replacing the init arguments and log names.

| Log | Kernel | Value of `--init-args` |
|---|---|---|
| `old-01.log` | `a2f4973be` | `/benchmark/seccomp/workloads/run.sh plain` |
| `current-01.log` | `b336ed03f` | `/benchmark/seccomp/workloads/run.sh plain` |
| `filtered-01.log` | `b336ed03f` | `/benchmark/seccomp/workloads/run.sh filter` |

Use a separate directory for these logs. Keep the same number for all
three boots in each round. Rotate the boot order between rounds.
The report pairs by number and shows medians and inclusive quartiles.
The combined column compares the filtered and pre-seccomp boots directly.

```sh
suite=test/initramfs/src/benchmark/seccomp/workloads
python3 -B "$suite/test_report.py"
python3 "$suite/report.py" /path/to/workload-logs
```
