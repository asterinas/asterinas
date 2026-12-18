#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Verify the messages emitted by the Dynamic Debug regression in qemu.log."""

import re
import sys
from pathlib import Path


def check(lines):
    # Match only the descriptors reserved by dynamic_debug.c. Other tests and
    # the guest assertion messages also print to this console.
    ansi = re.compile(r"\x1b\[[0-9;]*m")
    message = re.compile(r"\bDEBUG[ \t]*:[ \t]*(.*raw_fd = 9810[1-7]\b.*)")
    location = r"sys_fchdir:kernel/core/src/syscall/chdir\.rs:[1-9][0-9]*: "
    expected = [
        "raw_fd = 98101",
        "aster_core::syscall::chdir: raw_fd = 98102",
        "aster_core::syscall::chdir:" + location + "raw_fd = 98103",
        # 98104 runs with printing disabled. Re-enabling preserves fsl.
        location + "raw_fd = 98105",
        r"\[[0-9]+\] raw_fd = 98106 \[stack: \[[0-9a-f]+(?:, [0-9a-f]+){0,11}\]\]",
        "raw_fd = 98107",
    ]
    count = 0
    for number, line in enumerate(lines, 1):
        if "raw_fd" not in line:
            continue
        match = message.search(ansi.sub("", line.rstrip("\r\n")))
        if not match:
            continue
        actual = match[1]
        if count == len(expected):
            raise SystemExit(f"line {number}: extra Debug message {actual!r}")
        if not re.fullmatch(expected[count], actual):
            raise SystemExit(f"line {number}: expected {expected[count]!r}, got {actual!r}")
        count += 1
    if count != len(expected):
        raise SystemExit(f"missing Debug message matching {expected[count]!r}")
    print("Dynamic Debug output flags passed")


if __name__ == "__main__":
    with Path(sys.argv[1]).open(errors="replace") as log:
        check(log)
