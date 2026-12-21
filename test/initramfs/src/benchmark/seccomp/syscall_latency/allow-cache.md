# Seccomp bitmap allow cache on x86-64

A set bit lets a syscall skip interpretation of the entire filter chain.
The kernel sets it only when every filter returns plain
`SECCOMP_RET_ALLOW` for that number, for all arguments and instruction
pointers. A clear bit requests full interpretation.

At installation, the verifier checks a program before the kernel follows
its reachable path for each native syscall number from 0 through 511.
The proof recognizes loads of the number and architecture, immediate
AND, unconditional jumps, immediate comparisons and constant returns.
If the path reads an argument or the instruction pointer, executes an
unsupported opcode or returns anything besides plain ALLOW, its bit stays
clear. For example, `LOG` permits a call but requires an audit record.
The `LD IMM` padding in the default length sweep also prevents a hit.
This follows the conservative instruction subset of
[Linux's allow cache](https://github.com/torvalds/linux/blob/v6.16/kernel/seccomp.c#L697-L813).

The kernel builds the new program's bitmap before acquiring process locks.
Under the task-set lock it intersects eight 64-bit words with the current
head's bitmap and stores the result in the new immutable node. The bitmap adds
64 bytes per filter node. Fork and TSYNC share both the chain and its proof.

Entry still takes the enabled thread's policy snapshot. Only a live filter
policy can use the bitmap. A miss, a different ABI or an out-of-range
number runs the full chain. A TRACE retry uses the updated number and a
fresh snapshot. The disabled and strict paths retain their existing rules.

## Workloads

Run the same benchmark binary in each freshly booted guest.

```sh
/benchmark/seccomp/syscall_latency/run.sh --allow-cache 500000 50000
```

The command tests 1, 2, 4 and 16 filters, with five fresh children per
policy and depth. Each child records its own unfiltered latency, the time
to install its entire chain and its filtered latency. Each latency timer
covers 500,000 `getppid` calls after 50,000 warm-ups. The probes run
outside all timed regions.

- **Selective** alternates a six-instruction write rule and a four-instruction
  unlink rule, starting with the write rule. The child checks an allowed
  zero-byte write and a denied descriptor. With at least two layers it also
  checks that unlink returns `EPERM`. On targets without `SYS_unlink`,
  the rule and probe use `SYS_unlinkat`.
- **Arg64** repeats the existing 64-instruction policy. It reads argument
  zero on every path and denies a sentinel value with `EACCES`. Every
  `getppid` therefore takes the interpreter path.

| Syscall | Write rule | Unlink rule | Chain | Entry behavior |
| --- | ---: | ---: | ---: | --- |
| `getppid` | 1 | 1 | 1 | Skip interpretation |
| `write` | 0 | 1 | 0 | Check the descriptor |
| `unlink` | 1 | 0 | 0 | Evaluate and deny |

Compare kernels **within** a policy and depth. The two policies execute
different instructions, so the timing difference between them cannot
isolate the effect of a cache hit.

## Paired measurements

The reference kernel is `460456418` with the disabled-mode fast path.
The second uses the bitmap implementation in `0fb8e2c59`. Both use the same
`release-lto` profile, generated dependency lockfile, benchmark binary
and initramfs. Follow the [direct KVM instructions](README.md#reproduce-the-microbenchmark)
with the command above as `--init-args` for both revisions. Build the
benchmark image from the revision containing `--allow-cache`.

Each of the 12 rounds booted both kernels with one virtual CPU and 8 GiB
of RAM. The first kernel alternated between rounds. The [paired CSV](allow-cache.csv)
contains the median of five children for each metric, policy, depth and
boot. The tables show medians across rounds. The paired change is the
median of the 12 within-round changes. For the relative change, divide
each paired change by its own reference value before taking the median.
The interval covers the middle 50% of the paired changes. Installation
covers the entire chain.

### Filtered call latency

| Policy | Layers | Off (ns) | On (ns) | Paired Δ (ns) | Δ Q1–Q3 (ns) | Paired Δ (%) | Faster rounds |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Selective | 1 | 177.7 | 173.5 | −3.3 | −6.5 to +0.5 | −1.8% | 7/12 |
| Selective | 2 | 180.1 | 172.9 | −7.1 | −10.4 to −4.2 | −3.9% | 11/12 |
| Selective | 4 | 186.2 | 170.3 | −14.9 | −19.6 to −10.3 | −8.1% | 12/12 |
| Selective | 16 | 237.8 | 173.2 | −64.3 | −67.0 to −63.0 | −27.1% | 12/12 |
| Arg64 | 1 | 224.9 | 232.3 | +7.3 | +2.2 to +11.2 | +3.2% | 2/12 |
| Arg64 | 2 | 287.7 | 296.9 | +9.4 | +6.8 to +14.2 | +3.2% | 0/12 |
| Arg64 | 4 | 420.2 | 439.7 | +20.0 | +15.6 to +22.1 | +4.7% | 1/12 |
| Arg64 | 16 | 1170.5 | 1298.3 | +126.0 | +94.0 to +142.1 | +10.7% | 0/12 |

### Installation cost

| Policy | Layers | Off (µs) | On (µs) | Paired Δ (µs) |
| --- | ---: | ---: | ---: | ---: |
| Selective | 1 | 3.91 | 5.88 | +2.38 |
| Selective | 2 | 5.55 | 9.32 | +3.90 |
| Selective | 4 | 6.83 | 13.03 | +6.43 |
| Selective | 16 | 12.41 | 35.57 | +22.98 |
| Arg64 | 1 | 3.28 | 4.07 | +0.77 |
| Arg64 | 2 | 4.89 | 6.33 | +1.54 |
| Arg64 | 4 | 6.48 | 8.97 | +2.57 |
| Arg64 | 16 | 19.94 | 29.16 | +9.32 |

## Interpretation

With two selective filters, the cached kernel ran faster in 11 of 12
pairs. At 16 layers, skipping all 16 programs reduced call latency by
27.1%. The one-layer change was small relative to the run-to-run spread.
Installation took longer at every depth.

Arg64 missed on every call. At 16 layers, the paired slowdown was
10.7%. The increase persisted with either boot order and after subtracting
each boot's unfiltered baseline. The bitmap is checked only once, before
walking the chain. These timings include the interpreter and any changes
in code and data layout, so the slowdown cannot be attributed to the bit
test alone.

These measurements apply to synthetic filters on a single virtual CPU.
They do not estimate an application's hit rate or throughput.
