#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

"""Privileged Linux mount-namespace fixtures, not guest boot tests."""

import argparse
from pathlib import Path
import shutil
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", required=True)
    parser.add_argument("--cc", default="cc")
    args = parser.parse_args()
    work = Path(args.work_dir).absolute()
    work.mkdir()
    binary = work / "test"
    source = (
        Path(__file__).resolve().parents[1]
        / "test/initramfs/src/regression/fs/sysfs/device/virtio_fs.c"
    )
    subprocess.run(
        [args.cc, "-Wall", "-Wextra", "-Werror", str(source), "-o", str(binary)],
        check=True,
    )
    cases = [
        "zero",
        "single",
        "missing-member",
        "missing-bus",
        "missing-tree",
        "duplicate-member",
        "missing-driver-reverse",
    ]
    for case in cases:
        root = work / case
        (root / "devices").mkdir(parents=True)
        members = root / "bus/virtio/devices"
        driver = root / "bus/virtio/drivers/virtiofs"
        members.mkdir(parents=True)
        driver.mkdir(parents=True)
        if case not in ("zero", "missing-bus", "missing-tree"):
            device = root / "devices/platform/virtio7"
            device.mkdir(parents=True)
            for name, value in (
                ("device", "0x001a"),
                ("vendor", "0x1af4"),
                ("status", "0x0f"),
            ):
                attribute = device / name
                attribute.write_text(value)
                attribute.chmod(0o444)
            (device / "subsystem").symlink_to("/sys/bus/virtio")
            (device / "driver").symlink_to("/sys/bus/virtio/drivers/virtiofs")
            for parent in (members, driver):
                (parent / "virtio7").symlink_to("/sys/devices/platform/virtio7")
        if case == "missing-member":
            (members / "virtio7").unlink()
        if case == "missing-driver-reverse":
            (driver / "virtio7").unlink()
        if case == "missing-bus":
            shutil.rmtree(root / "bus")
        if case == "missing-tree":
            shutil.rmtree(root / "devices")
        if case == "duplicate-member":
            (members / "virtio8").symlink_to("/sys/devices/platform/virtio7")
        # The host's /sys is unchanged: the bind mount dies with this namespace.
        command = [
            "unshare",
            "--mount",
            "--propagation",
            "private",
            "sh",
            "-c",
            'mount --bind "$1" /sys && exec "$2"',
            "sh",
            str(root),
            str(binary),
        ]
        result = subprocess.run(
            command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
        )
        (work / f"{case}.log").write_text(result.stdout)
        expected = 0 if case in ("zero", "single") else 1
        if result.returncode != expected or ("FS_PASS" in result.stdout) != (
            expected == 0
        ):
            raise RuntimeError(
                f"{case}: unexpected result {result.returncode}: {result.stdout}"
            )
        print(f"{case}: PASS (exit {result.returncode})")


if __name__ == "__main__":
    main()
