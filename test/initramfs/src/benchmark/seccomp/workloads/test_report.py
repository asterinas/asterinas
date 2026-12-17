# SPDX-License-Identifier: MPL-2.0

import tempfile
import unittest
from pathlib import Path

import report


class WorkloadReport(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def log(self, name, mode):
        path = self.root / name
        lines = [f"BEGIN workload suite {mode}"]
        for label, case, prefix in report.CASES:
            lines.append(f"BEGIN workload {case}")
            if label == "SQLite":
                lines.append("       TOTAL...........   8.765s")
            else:
                lines.append(f"{prefix} 1.2345 microseconds")
            lines.append(f"PASS workload {case}")
        lines.append(f"PASS workload suite {mode}")
        path.write_bytes(("\r\r\n".join(lines) + "\r\r\n").encode())
        return path

    def test_pair_by_round_and_require_all_modes(self):
        self.log("old-01.log", "plain")
        self.log("current-01.log", "plain")
        path = self.log("filtered-02.log", "filter")
        with self.assertRaises(ValueError):
            report.read_rounds(self.root)
        path.rename(self.root / "filtered-01.log")
        (group,) = report.read_rounds(self.root)
        self.assertEqual(group["filtered"], [1.2345] * 4 + [8.765])
        self.log("filtered-1.log", "filter")
        with self.assertRaises(ValueError):
            report.read_rounds(self.root)

    def test_reject_incorrect_policy_and_partial_output(self):
        path = self.log("filtered-01.log", "plain")
        with self.assertRaises(ValueError):
            report.read_boot(path, True)
        path.write_bytes(path.read_bytes().replace(b"TOTAL", b"missing"))
        with self.assertRaises(ValueError):
            report.read_boot(path, False)

    def test_signed_changes_before_aggregation(self):
        self.assertEqual(report.change([100], [95]), "-5.0%")
        self.assertEqual(
            report.change([10, 100, 500], [20, 90, 600]), "+20.0% (5.0 to 60.0)"
        )


if __name__ == "__main__":
    unittest.main()
