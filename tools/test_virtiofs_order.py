#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

"""Boot a Q35 guest twice and verify tag mounting across a PCI slot swap.

The guest must run virtio_fs --two-shares, print FS_INIT_STATUS 0 after it
returns successfully, and power off. The supplied QEMU command provides
shared RAM but no filesystem devices. --work-dir must not already exist.
"""

import argparse
import json
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import time


def stop_process(process):
    """Reap the direct child and terminate its entire private process group."""
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        process.wait(timeout=2)
    except subprocess.TimeoutExpired:
        pass
    # A child can exit before its descendants, including after SIGTERM.
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    process.wait()


def check_round(text, mapping, returncode, expected_code):
    if returncode != expected_code:
        raise ValueError(f"unexpected QEMU exit status {returncode}")
    records = [
        line.rstrip("\r") for line in text.splitlines() if line.startswith("FS_")
    ]
    if len(records) != 7 or records[2:] != [
        "FS_COUNT 2",
        "FS_MARKER fs-alpha alpha-marker",
        "FS_MARKER fs-beta beta-marker",
        "FS_PASS",
        "FS_INIT_STATUS 0",
    ]:
        raise ValueError(
            f"incomplete, duplicate, or out-of-order guest results: {records}"
        )
    devices = []
    for line in records[:2]:
        match = re.fullmatch(
            r"FS_DEVICE /sys/devices/pci0000:00/(0000:00:[0-9a-f]+\.0)/virtio([0-9]+)",
            line,
        )
        if not match:
            raise ValueError(f"invalid PCI enumeration evidence: {line}")
        devices.append(match.groups())
    if {bdf for bdf, _ in devices} != set(mapping) or len(
        {int(index) for _, index in devices}
    ) != 2:
        raise ValueError(f"missing or duplicate PCI enumeration evidence: {devices}")
    return [
        mapping[bdf] for bdf, index in sorted(devices, key=lambda item: int(item[1]))
    ]


def check_orders(orders):
    if len(orders) != 2 or orders[1] != orders[0][::-1]:
        raise ValueError(f"enumeration did not reverse: {orders}")


def run(args):
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command or not math.isfinite(args.timeout) or args.timeout <= 0:
        raise ValueError("a boot command and a positive timeout are required")
    work = Path(args.work_dir).absolute()
    # Exclusive creation protects earlier evidence and rejects existing symlinks.
    work.mkdir(parents=True, exist_ok=False)
    result = {"result": "FAIL"}
    try:
        orders = []
        for tag in ("alpha", "beta"):
            share = work / tag
            share.mkdir()
            (share / "marker").write_text(f"{tag}-marker\n")
        for round_index, slots in enumerate((("10", "11"), ("11", "10")), 1):
            processes, logs = [], []
            try:
                for tag in ("alpha", "beta"):
                    socket = work / f"{tag}.sock"
                    log = (work / f"round{round_index}-{tag}-virtiofsd.log").open("w")
                    logs.append(log)
                    backend = subprocess.Popen(
                        [
                            args.virtiofsd,
                            "--shared-dir",
                            str(work / tag),
                            "--socket-path",
                            str(socket),
                            "--cache",
                            "never",
                        ],
                        stdout=log,
                        stderr=log,
                        start_new_session=True,
                    )
                    processes.append(backend)
                    deadline = time.monotonic() + 30
                    while not socket.is_socket():
                        if backend.poll() is not None or time.monotonic() >= deadline:
                            raise RuntimeError(
                                f"backend {tag} failed; inspect {log.name}"
                            )
                        time.sleep(0.1)
                devices, mapping = [], {}
                for tag, slot in zip(("alpha", "beta"), slots):
                    mapping[f"0000:00:{slot}.0"] = f"fs-{tag}"
                    devices += [
                        "-chardev",
                        f"socket,id=fs{tag},path={work}/{tag}.sock",
                        "-device",
                        f"vhost-user-fs-pci,chardev=fs{tag},tag=fs-{tag},bus=pcie.0,addr=0x{slot}",
                    ]
                argv = command + devices
                (work / f"round{round_index}-command.json").write_text(
                    json.dumps({"argv": argv, "pci_to_tag": mapping}, indent=2) + "\n"
                )
                if any(process.poll() is not None for process in processes):
                    raise RuntimeError("backend exited before boot")
                logfile = work / f"round{round_index}.log"
                with logfile.open("w") as output:
                    guest = subprocess.Popen(
                        argv,
                        stdout=output,
                        stderr=subprocess.STDOUT,
                        start_new_session=True,
                    )
                    processes.append(guest)
                    code = guest.wait(timeout=args.timeout)
                orders.append(
                    check_round(
                        logfile.read_text(errors="replace"),
                        mapping,
                        code,
                        args.success_exit_code,
                    )
                )
            finally:
                for process in reversed(processes):
                    stop_process(process)
                for log in logs:
                    log.close()
                for tag in ("alpha", "beta"):
                    socket = work / f"{tag}.sock"
                    if socket.is_socket():
                        socket.unlink()
        check_orders(orders)
        result = {"result": "PASS", "orders": orders}
        print(json.dumps(result))
    except BaseException as error:
        result["error"] = str(error) or type(error).__name__
        raise
    finally:
        (work / "result.json").write_text(json.dumps(result, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", required=True)
    parser.add_argument("--virtiofsd", default="/usr/libexec/virtiofsd")
    parser.add_argument("--timeout", type=float, default=600)
    parser.add_argument(
        "--success-exit-code",
        type=int,
        choices=(0, 33),
        default=0,
        help="0 for Linux; 33 for Asterinas isa-debug-exit success",
    )
    parser.add_argument("command", nargs=argparse.REMAINDER)

    def terminate(_signal, _frame):
        raise InterruptedError("test interrupted by signal")

    signal.signal(signal.SIGTERM, terminate)
    run(parser.parse_args())


if __name__ == "__main__":
    main()
