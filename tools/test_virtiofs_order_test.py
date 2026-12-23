#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

"""Host validation/cleanup regressions; these are not guest boot tests."""

import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import unittest

from test_virtiofs_order import check_orders, check_round, run, stop_process


MAPPING = {"0000:00:10.0": "fs-alpha", "0000:00:11.0": "fs-beta"}
TEXT = "\n".join(
    [
        "FS_DEVICE /sys/devices/pci0000:00/0000:00:10.0/virtio4",
        "FS_DEVICE /sys/devices/pci0000:00/0000:00:11.0/virtio9",
        "FS_COUNT 2",
        "FS_MARKER fs-alpha alpha-marker",
        "FS_MARKER fs-beta beta-marker",
        "FS_PASS",
        "FS_INIT_STATUS 0",
        "",
    ]
)


class ValidationTests(unittest.TestCase):
    def test_complete_round(self):
        self.assertEqual(check_round(TEXT, MAPPING, 0, 0), ["fs-alpha", "fs-beta"])
        self.assertEqual(
            check_round(TEXT.replace("\n", "\r\n"), MAPPING, 33, 33),
            ["fs-alpha", "fs-beta"],
        )

    def test_reject_incomplete_or_false_results(self):
        for text in (
            TEXT.replace("FS_INIT_STATUS 0\n", ""),
            TEXT.replace("FS_INIT_STATUS 0", "FS_INIT_STATUS 256"),
            TEXT.replace("FS_COUNT 2", "FS_COUNT 0"),
            TEXT.replace("FS_COUNT 2", "FS_COUNT 1"),
            TEXT.replace("alpha-marker", "wrong-marker"),
            TEXT.replace("FS_MARKER fs-alpha alpha-marker\n", ""),
            TEXT + "FS_PASS\n",
            TEXT.replace("virtio9", "virtio4"),
            TEXT.replace("00:11.0", "00:12.0"),
            TEXT.replace(
                "FS_MARKER fs-alpha alpha-marker\nFS_MARKER fs-beta beta-marker",
                "FS_MARKER fs-beta beta-marker\nFS_MARKER fs-alpha alpha-marker",
            ),
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                check_round(text, MAPPING, 0, 0)
        for code in (1, 33, -15):
            with self.subTest(code=code), self.assertRaises(ValueError):
                check_round(TEXT, MAPPING, code, 0)

    def test_order_must_reverse(self):
        check_orders([["a", "b"], ["b", "a"]])
        with self.assertRaises(ValueError):
            check_orders([["a", "b"], ["a", "b"]])

    def test_invalid_timeout_never_creates_work(self):
        with tempfile.TemporaryDirectory() as directory:
            for timeout in (0, -1, float("nan"), float("inf")):
                work = Path(directory) / "unused"
                args = argparse.Namespace(command=["/usr/bin/false"], timeout=timeout,
                                          work_dir=str(work))
                with self.assertRaises(ValueError):
                    run(args)
                self.assertFalse(work.exists())

    def test_process_timeout_cleanup(self):
        child = subprocess.Popen(
            [
                sys.executable,
                "-c",
                "import signal,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); time.sleep(60)",
            ],
            start_new_session=True,
        )
        with self.assertRaises(subprocess.TimeoutExpired):
            child.wait(timeout=0.1)
        stop_process(child)
        self.assertIsNotNone(child.poll())

    def test_backend_failure_and_existing_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory) / "run"
            args = argparse.Namespace(
                command=["/usr/bin/false"],
                timeout=1,
                work_dir=str(work),
                virtiofsd="/usr/bin/false",
                success_exit_code=0,
            )
            with self.assertRaises(RuntimeError):
                run(args)
            self.assertEqual(
                json.loads((work / "result.json").read_text())["result"], "FAIL"
            )
            (work / "sentinel").write_text("keep")
            with self.assertRaises(FileExistsError):
                run(args)
            self.assertEqual((work / "sentinel").read_text(), "keep")
            self.assertFalse(any(work.glob("*.sock")))

    def test_conflict_keeps_live_socket_and_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            (work / "alpha").mkdir()
            (work / "alpha" / "marker").write_text("original")
            (work / "result.json").write_text("original result")
            with socket.socket(socket.AF_UNIX) as server:
                server.bind(str(work / "alpha.sock"))
                server.listen(1)
                args = argparse.Namespace(
                    command=["/usr/bin/false"],
                    timeout=1,
                    work_dir=directory,
                    virtiofsd="/usr/bin/false",
                    success_exit_code=0,
                )
                with self.assertRaises(FileExistsError):
                    run(args)
                with socket.socket(socket.AF_UNIX) as client:
                    client.connect(str(work / "alpha.sock"))
                    connection, _ = server.accept()
                    connection.close()
                self.assertEqual((work / "alpha" / "marker").read_text(), "original")
                self.assertEqual((work / "result.json").read_text(), "original result")

    def test_second_backend_failure_and_guest_timeout(self):
        for fail_beta in (True, False):
            with (
                self.subTest(fail_beta=fail_beta),
                tempfile.TemporaryDirectory() as directory,
            ):
                backend = Path(directory) / "backend"
                backend.write_text(
                    f"#!{sys.executable}\n"
                    + "import os,socket,sys,time\nfrom pathlib import Path\n"
                    + "p=sys.argv[sys.argv.index('--socket-path')+1]\n"
                    + ("if 'beta.sock' in p: sys.exit(1)\n" if fail_beta else "")
                    + "Path(p+'.pid').write_text(str(os.getpid()))\n"
                    + "s=socket.socket(socket.AF_UNIX);s.bind(p);s.listen();time.sleep(60)\n"
                )
                backend.chmod(0o700)
                work = Path(directory) / "run"
                args = argparse.Namespace(
                    command=[sys.executable, "-c", "import time;time.sleep(60)"],
                    timeout=0.1,
                    work_dir=str(work),
                    virtiofsd=str(backend),
                    success_exit_code=0,
                )
                with self.assertRaises((RuntimeError, subprocess.TimeoutExpired)):
                    run(args)
                self.assertEqual(
                    json.loads((work / "result.json").read_text())["result"], "FAIL"
                )
                self.assertFalse(any(work.glob("*.sock")))
                for pidfile in work.glob("*.pid"):
                    with self.assertRaises(ProcessLookupError):
                        os.kill(int(pidfile.read_text()), 0)


if __name__ == "__main__":
    unittest.main()
