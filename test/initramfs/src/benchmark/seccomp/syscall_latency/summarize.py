#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

"""Summarize one complete seccomp-bench CSV or guest log per boot."""

import argparse
import math
from itertools import product
from pathlib import Path
from statistics import median, quantiles

HEADER = "layers,instructions,parameter_policy,install_ns,syscall_ns,baseline_ns,repeat"
CONTROL = (0, 0, 0)
CASES = [CONTROL, (1, 1, 0), *product((1, 4, 16), (4, 64, 512), (0, 1))]
REPEATS = range(1, 6)


def read_boot(path, cases):
    lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    if lines.count(HEADER) != 1:
        raise ValueError(f"{path}: expected one CSV header")

    samples = {case: {} for case in cases}
    for line in lines[lines.index(HEADER) + 1 :]:
        if not line.partition(",")[0].isdigit():
            continue
        fields = line.split(",")
        if len(fields) != 7:
            raise ValueError(f"{path}: malformed sample {line}")
        layers, length, policy, install, after, before, repeat = fields
        case = int(layers), int(length), int(policy)
        repeat = int(repeat)
        if case not in samples or repeat not in REPEATS or repeat in samples[case]:
            raise ValueError(f"{path}: unexpected or duplicate sample {line}")

        before, after, install = float(before), float(after), int(install)
        if not all(math.isfinite(t) and t > 0 for t in (before, after)):
            raise ValueError(f"{path}: invalid latency in {line}")
        if install < 0 or (case == CONTROL and install != 0):
            raise ValueError(f"{path}: invalid installation time in {line}")
        samples[case][repeat] = before, after, install

    for case, rows in samples.items():
        if len(rows) != len(REPEATS):
            raise ValueError(f"{path}: incomplete samples for {case}")
    return samples


def metrics(before, after, install=0):
    delta = after - before
    return before, after, delta, 100 * delta / before, install / 1000


def baseline(path):
    # Both batches in a control child are unfiltered and equally long.
    rows = read_boot(path, [CONTROL])[CONTROL]
    return median((a + b) / 2 for a, b, _ in rows.values())


def summarize(logs, reference):
    if reference is not None and len(reference) != len(logs):
        raise ValueError("expected one reference per boot")
    paths = logs + (reference or [])
    if len({path.resolve() for path in paths}) != len(paths):
        raise ValueError("duplicate log path")

    if reference:
        # Pair by boot order, never by the speed of a particular run.
        return {
            CONTROL: [
                metrics(baseline(old), baseline(new))
                for old, new in zip(reference, logs)
            ]
        }

    boots = {case: [] for case in CASES}
    for path in logs:
        for case, samples in read_boot(path, CASES).items():
            # Compute each child's delta before aggregating within its boot.
            rows = [metrics(*sample) for sample in samples.values()]
            boots[case].append(tuple(map(median, zip(*rows))))
    return boots


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", type=Path, nargs="+")
    parser.add_argument(
        "--reference",
        type=Path,
        nargs="+",
        help="use matched --baseline-only logs as the unmodified kernel baseline",
    )
    args = parser.parse_args()
    try:
        boots = summarize(args.logs, args.reference)
    except (ValueError, OSError) as error:
        parser.error(str(error))

    count = len(args.logs)
    if args.reference:
        unit = "boot pair" if count == 1 else "boot pairs"
        print(f"{count} {unit} without filters (reference to current)")
    else:
        unit = "boot" if count == 1 else "boots"
        print(f"{count} {unit}, {len(REPEATS)} pairs per case per boot")
    print(
        "| Layers | Insns | Args | Before ns | After ns | Delta ns | "
        "Delta Q1 to Q3 ns | Delta % | Install us |"
    )
    print("|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for (layers, length, policy), rows in boots.items():
        before, after, delta, pct, install = map(median, zip(*rows))
        spread = "n/a"
        if len(rows) > 1:
            q1, _, q3 = quantiles([r[2] for r in rows], method="inclusive")
            spread = f"{q1:.1f} to {q3:.1f}"
        print(
            f"| {layers} | {length} | {policy} | {before:.1f} | {after:.1f} | "
            f"{delta:+.1f} | {spread} | {pct:+.1f} | {install:.2f} |"
        )


if __name__ == "__main__":
    main()
