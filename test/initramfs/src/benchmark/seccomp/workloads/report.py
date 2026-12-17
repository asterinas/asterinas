#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

"""Compare old, current and filtered workload logs with matching round IDs."""

import argparse
import math
import re
from pathlib import Path
from statistics import median, quantiles

MODES = ("old", "current", "filtered")
CASES = [
    ("getppid", "lmbench/process_getppid_lat", "Simple syscall:"),
    ("read", "lmbench/vfs_read_lat", "Simple read:"),
    ("pipe", "lmbench/pipe_lat", "Pipe latency:"),
    ("fork", "lmbench/process_fork_lat", "Process fork+exit:"),
    ("SQLite", "sqlite/ramfs_benchmarks", "TOTAL"),
]


def read_boot(path, filtered):
    text = path.read_text(encoding="utf-8-sig", errors="replace")
    mode = "filter" if filtered else "plain"
    if text.count(f"BEGIN workload suite {mode}\n") != 1 or text.count(
        f"PASS workload suite {mode}\n"
    ) != 1:
        raise ValueError(f"{path}: incomplete suite or incorrect policy")

    values = []
    for name, case, prefix in CASES:
        start, end = f"BEGIN workload {case}\n", f"PASS workload {case}\n"
        if text.count(start) != 1 or text.count(end) != 1:
            raise ValueError(f"{path}: incomplete or duplicate {name}")
        result = text[text.index(start) + len(start) : text.index(end)]
        pattern = re.escape(prefix) + r" +([0-9.]+) microseconds"
        if name == "SQLite":
            pattern = r" *TOTAL\.+ +([0-9.]+)s"
        matches = re.findall("^" + pattern + "$", result, re.MULTILINE)
        if len(matches) != 1:
            raise ValueError(f"{path}: expected one {name} measurement")
        value = float(matches[0])
        if not math.isfinite(value) or value <= 0:
            raise ValueError(f"{path}: invalid {name} result")
        values.append(value)
    return values


def read_rounds(folder):
    rounds = {}
    for path in folder.glob("*.log"):
        match = re.fullmatch(r"(old|current|filtered)-(\d+)\.log", path.name)
        if not match:
            continue
        mode, number = match.groups()
        group = rounds.setdefault(int(number), {})
        if mode in group:
            raise ValueError(f"{path}: duplicate boot in round {number}")
        group[mode] = read_boot(path, mode == "filtered")
    if not rounds or any(set(group) != set(MODES) for group in rounds.values()):
        raise ValueError("each round needs old-N.log, current-N.log and filtered-N.log")
    return list(rounds.values())


def change(before, after):
    # Preserve the pairing, including for the direct old-to-filtered comparison.
    pct = [100 * (b - a) / a for a, b in zip(before, after)]
    result = f"{median(pct):+.1f}%"
    if len(pct) > 1:
        q1, _, q3 = quantiles(pct, method="inclusive")
        result += f" ({q1:.1f} to {q3:.1f})"
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path, help="one log per configuration and round")
    args = parser.parse_args()
    try:
        groups = read_rounds(args.folder)
    except (ValueError, OSError) as error:
        parser.error(str(error))

    unit = "round" if len(groups) == 1 else "rounds"
    print(f"{len(groups)} matched {unit} (lmbench in us, SQLite in s).")
    if len(groups) > 1:
        print("Percentage changes show medians with Q1 to Q3 in parentheses.")
    else:
        print("Additional rounds are required to report quartiles.")
    print("| Workload | Old | Current | Filtered | Branch | Policy | Combined |")
    print("|---|---:|---:|---:|---:|---:|---:|")
    for i, (label, _, _) in enumerate(CASES):
        old, current, filtered = [[g[mode][i] for g in groups] for mode in MODES]
        print(
            f"| {label} | {median(old):.5f} | {median(current):.5f} | "
            f"{median(filtered):.5f} | {change(old, current)} | "
            f"{change(current, filtered)} | {change(old, filtered)} |"
        )


if __name__ == "__main__":
    main()
