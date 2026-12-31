# SPDX-License-Identifier: MPL-2.0

"""Compare the guest and host monotonic clocks on x86.

Inside the development container, run "python3 check.py make-initramfs /tmp/clock.cpio".
Build a kernel with cargo osdk build --release --initramfs /tmp/clock.cpio
--kcmd-args=rdinit=/init --kcmd-args=console=ttyS0 --kcmd-args=earlycon
--kcmd-args=loglevel=info. Boot the resulting ISO
on q35. For microvm, add --scheme microvm --boot-method=vmm-direct
--grub-boot-protocol=multiboot2 and boot the resulting ELF with
-initrd /tmp/clock.cpio -append 'rdinit=/init console=ttyS0 earlycon loglevel=info'.

Run "check -- qemu-system-x86_64 ..." with -serial stdio and -display none.
Use TCG with the Icelake-Server CPU model and pass --expect-pit to exercise
and verify PIT calibration. Enable kernel info logging for this check.
"""

import argparse
import os
from pathlib import Path
import selectors
import subprocess
import tempfile
import time


def make_initramfs(output):
    source = Path(__file__).with_name("probe.c").resolve()
    with tempfile.TemporaryDirectory() as directory:
        subprocess.run(
            ["cc", "-static", "-O2", "-Wall", "-Wextra", "-o", "init", str(source)],
            cwd=directory,
            check=True,
        )
        with output.open("wb") as archive:
            subprocess.run(
                ["cpio", "--quiet", "-o", "-H", "newc"],
                input=b"init\n",
                stdout=archive,
                cwd=directory,
                check=True,
            )


def check_clock(command, timeout, expect_pit):
    guest_interval = 2
    tolerance = 0.05  # Allow 100 ms over the two-second interval for scheduling and I/O.
    start_marker = b"clock probe start"
    elapsed_marker = b"clock probe elapsed ns "
    deadline = time.monotonic() + timeout
    saw_pit = False
    start = None
    pending = b""

    with (
        subprocess.Popen(
            command,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        ) as process,
        selectors.DefaultSelector() as selector,
    ):
        try:
            selector.register(process.stdout, selectors.EVENT_READ)
            while selector.select(timeout=max(0, deadline - time.monotonic())):
                output = os.read(process.stdout.fileno(), 65536)
                received = time.monotonic()
                if not output:
                    raise RuntimeError("guest exited before reporting the clock interval")
                print(output.decode(errors="replace"), end="", flush=True)
                pending += output
                while b"\n" in pending:
                    line, _, pending = pending.partition(b"\n")
                    line = line.strip()
                    if b"TSC frequency source: PIT" in line:
                        saw_pit = True
                    elif line == start_marker:
                        start = received
                        deadline = min(deadline, start + 10)
                    elif start is not None and line.startswith(elapsed_marker):
                        guest = int(line[len(elapsed_marker) :]) / 1e9
                        host = received - start
                        print(f"clock probe: guest {guest:.3f}s, host {host:.3f}s")
                        allowed_error = guest_interval * tolerance
                        if abs(host - guest) > allowed_error:
                            raise RuntimeError("guest and host clock intervals differ")
                        if guest < guest_interval - allowed_error:
                            raise RuntimeError("guest sleep ended too early")
                        if guest > guest_interval + allowed_error:
                            print(f"clock probe: late wakeup by {guest - guest_interval:.3f}s")
                        if expect_pit and not saw_pit:
                            raise RuntimeError("guest did not report using PIT calibration")
                        return
                if time.monotonic() >= deadline:
                    break
            raise RuntimeError("timed out waiting for the guest clock probe")
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    build = modes.add_parser("make-initramfs")
    build.add_argument("output", type=Path)
    check = modes.add_parser("check")
    check.add_argument("--timeout", type=int, default=180)
    check.add_argument("--expect-pit", action="store_true")
    check.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.mode == "make-initramfs":
        make_initramfs(args.output)
        return
    command = args.command
    if command and command[0] == "--":
        command = command[1:]
    if not command or Path(command[0]).name != "qemu-system-x86_64":
        check.error("pass qemu-system-x86_64 directly as the boot command")
    try:
        check_clock(command, args.timeout, args.expect_pit)
    except RuntimeError as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
