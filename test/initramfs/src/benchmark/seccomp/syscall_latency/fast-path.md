# Seccomp fast path on x86-64

[Commit `2868dfa5a`](https://github.com/Jerome-Yao/asterinas/commit/2868dfa5a6e24fa3cd2fc5c511c6ae515862ac51)
reduced unfiltered `getppid` latency by **19.5%** relative to its parent.
With one 64-instruction argument filter, latency fell by **6.3%**.
Both comparisons favored the new kernel in all 12 matched rounds.

The change lets a live thread with seccomp disabled skip the policy lock and evaluation.
The x86 check for strict mode on user entry also reads the mode atomically.
An active filter still requires a locked policy snapshot on syscall entry.

## Unfiltered calls

The three builds were measured together.
The kernel before seccomp support is `a2f4973be`, the parent is `fa0cfc7b6`,
and the fast path is `2868dfa5a`.

| Unfiltered comparison | Before (ns) | After (ns) | Paired Δ (ns) | Δ Q1–Q3 (ns) | Paired Δ (%) |
|---|---:|---:|---:|---:|---:|
| Before seccomp → parent | 84.9 | 140.4 | +55.3 | 54.4 to 56.0 | +65.8 |
| Before seccomp → fast path | 84.9 | 112.6 | +27.9 | 26.9 to 29.0 | +33.8 |
| Parent → fast path | 140.4 | 112.6 | -26.8 | -27.6 to -26.3 | -19.5 |

The gap to the pre-seccomp kernel fell by about half.
That gap includes other changes on the branch.
Only the last row isolates the fast path commit.
Omitting any one round left a median saving of 26.75–26.77 ns.
The static kernel size (ELF text, data and BSS) grew from
5,698,436 to 5,698,612 bytes relative to the parent (+176 bytes of text).

## Active filters

With one 64-instruction argument filter, total latency fell from
185.4 ns on the parent to 172.7 ns on the new kernel, a paired reduction of 11.6 ns
(Q1 to Q3, 9.4–14.1 ns).
A separate comparison measures the cost of **enabling** the filter
relative to each child's own unfiltered batch.
The unfiltered path improved more, widening the gap between the two paths.

| Build | Baseline (ns) | Filtered (ns) | Added (ns) | Added (%) | Install (µs) |
|---|---:|---:|---:|---:|---:|
| Parent | 141.0 | 185.4 | +45.1 | +32.6 | 1.40 |
| Fast path | 113.4 | 172.7 | +59.0 | +52.7 | 1.86 |
| Linux 6.16.0 | 50.5 | 71.8 | +20.9 | +41.3 | 13.66 |

The paired change in installation time was +0.18 µs
(Q1 to Q3, -0.35 to +0.92 µs).
On the new kernel, repeating the batch without a filter changed latency by -2.3 ns.
One bare `RET ALLOW` added 21.6 ns.
The table gives the extra time per successful call for both policies.
Installation covers the whole argument-checking chain on Asterinas.
The two controls and 18 filter configurations give 100 paired samples per boot.

| Layers | Instructions per layer | Asterinas allow (ns) | Asterinas arg (ns) | Linux allow (ns) | Linux arg (ns) | Asterinas install (µs) |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 4 | 22.5 | 22.7 | 20.2 | 20.7 | 1.31 |
| 1 | 64 | 57.8 | 59.0 | 19.8 | 20.9 | 1.86 |
| 1 | 512 | 313.3 | 310.7 | 31.9 | 32.9 | 2.91 |
| 4 | 4 | 31.7 | 28.0 | 69.5 | 73.1 | 2.50 |
| 4 | 64 | 206.8 | 207.9 | 71.5 | 73.4 | 4.24 |
| 4 | 512 | 1198.0 | 1206.4 | 116.7 | 116.1 | 8.17 |
| 16 | 4 | 72.3 | 68.1 | 263.9 | 275.5 | 6.91 |
| 16 | 64 | 804.2 | 822.5 | 263.8 | 261.6 | 13.99 |
| 16 | 512 | 4821.4 | 4848.9 | 495.4 | 500.6 | 51.33 |

Long chains showed less consistent changes.
At 16 layers of 64 instructions, absolute latency with argument checks
rose by a paired 2.3% (Q1 to Q3, -0.7% to +4.0%).
At 16 layers of 512 instructions it changed by -0.3% (-1.7% to +1.5%).

## Application workloads

Each of six matched rounds used three fresh boots.
**Old** is the pre-seccomp kernel.
**Branch** and **Filtered** are the fast path kernel without a filter
and with one inherited 64-instruction argument filter, respectively.
The last two columns show median within-round changes with Q1 to Q3 in parentheses.

| Workload | Old | Branch | Filtered | Branch vs. old | Filtered vs. branch |
|---|---:|---:|---:|---:|---:|
| lmbench `getppid` (µs) | 0.0921 | 0.1204 | 0.1837 | +31.1% (30.3 to 33.3) | +52.1% (50.9 to 53.6) |
| lmbench `read` (µs) | 0.1151 | 0.1441 | 0.2040 | +25.2% (24.6 to 28.4) | +41.2% (41.0 to 42.0) |
| Pipe round trip (µs) | 1.8953 | 2.0497 | 2.3097 | +10.7% (7.0 to 12.5) | +13.6% (11.2 to 14.9) |
| `fork` and exit (µs) | 99.9205 | 104.6008 | 105.2778 | +5.5% (0.0 to 9.1) | +3.5% (-0.1 to 5.1) |
| SQLite on ramfs (s) | 47.257 | 50.782 | 55.180 | +8.2% (4.2 to 10.1) | +9.5% (7.9 to 12.5) |

SQLite ran longer in all six rounds for both comparisons.
Comparing Filtered directly with Old gave a median change of +15.7%
(Q1 to Q3, +14.4% to +23.1%).
For `fork` and exit, the middle half of the policy changes included zero.

The workload boots compare the branch with the pre-seccomp kernel
and measure the additional cost of installing a policy.
They cannot isolate the fast path commit's effect on SQLite.
The [earlier workload study](README.md#workload-cross-check-on-asterinas)
used 12 rounds on a different revision. Its absolute times are reported separately.

## Reproduction and checks

Use the [direct KVM setup](README.md#reproduce-the-microbenchmark)
and [workload launcher](README.md#reproduce-the-workload-comparison).
Use a common initramfs across all kernel builds within each suite.
For the workload logs, use `a2f4973be` as `old` and `2868dfa5a`
as both `current` and `filtered`.

- The host was an Intel Core i9-14900HX under WSL2 with QEMU 10.2.1 and KVM.
  Each timing boot used one vCPU, 8 GiB and affinity to logical CPUs 4 and 5.
  All three Asterinas builds used Rust `nightly-2026-11-16`, `release-lto`
  and identical OSDK-generated lockfiles. Linux used `mitigations=off`.
- [Syscall rounds](fast-path-calls.csv) cover 12 rounds of serial boots.
  Run the three unfiltered revisions, then the parent, fast path and Linux matrices.
  Rotate this order once per pair of rounds and reverse it in each second round.
  Each boot runs five children per case.
  For `--baseline-only`, each child averages two batches of 1,000,000 calls
  after 100,000 warm-up calls per batch.
  For the matrix, each batch uses
  10,000 warm-up and 100,000 timed calls. The `arg64` columns are boot medians
  of the five post-installation latencies.
- [Workload rounds](fast-path-workloads.csv) include each of the six possible
  orders once. Two additional parent boots during the first round are excluded.
  Each boot runs four lmbench cases and SQLite 3.48.0 on ramfs
  (`--size 1000`, sum of 32 timed steps).
- Pair by round before computing changes. Divide each change by that round's
  reference value for percentages. For policy costs, first compute each child's
  change and take the boot median. Report each column's median independently
  and use inclusive quartiles. Small workload changes are sensitive to noise
  with only one observation per boot order.

All 173 `aster-core` kernel tests passed, including 16 seccomp tests.
The 22-program regression suite reported 295 passed and zero failed in each run.
We ran it once with one vCPU and three times with four vCPUs.
