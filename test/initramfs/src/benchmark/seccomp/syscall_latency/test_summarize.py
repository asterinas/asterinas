# SPDX-License-Identifier: MPL-2.0

import tempfile
import unittest
from pathlib import Path

import summarize


class PairedMeasurements(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def log(self, name, pairs, cases):
        path = self.root / name
        lines = ["guest startup", summarize.HEADER]
        for repeat, (before, after) in enumerate(pairs, 1):
            for layers, length, policy in cases:
                lines.append(
                    f"{layers},{length},{policy},{layers * 1000},"
                    f"{after:.3f},{before:.3f},{repeat}"
                )
        path.write_text("\n".join(lines) + "\n")
        return path

    def test_pair_before_taking_medians(self):
        pairs = [(100, 300), (101, 110), (102, 120), (300, 330), (800, 1000)]
        path = self.log("matrix", pairs, summarize.CASES)
        row = summarize.summarize([path], None)[1, 64, 1][0]
        before, after, delta, pct, install = row
        self.assertEqual((before, after, delta, install), (102, 300, 30, 1))
        self.assertAlmostEqual(pct, 100 * 18 / 102)

    def test_compare_unfiltered_boot_pairs_in_order(self):
        control = [summarize.CONTROL]
        old = [
            self.log("before1", [(90, 110)] * 5, control),
            self.log("before2", [(80, 100)] * 5, control),
        ]
        new = [
            self.log("after1", [(85, 105)] * 5, control),
            self.log("after2", [(130, 140)] * 5, control),
        ]
        rows = summarize.summarize(new, old)[summarize.CONTROL]
        self.assertEqual(rows, [(100, 95, -5, -5, 0), (90, 135, 45, 50, 0)])

    def test_reject_unpaired_or_reused_logs(self):
        path = self.log("control", [(10, 11)] * 5, [summarize.CONTROL])
        with self.assertRaisesRegex(ValueError, "one reference per boot"):
            summarize.summarize([path, path], [path])
        with self.assertRaisesRegex(ValueError, "duplicate log path"):
            summarize.summarize([path], [path])

    def test_csv_with_bom_and_windows_line_endings(self):
        path = self.log("control", [(10, 11)] * 5, [summarize.CONTROL])
        csv = "\r\n".join(path.read_text().splitlines()[1:])
        path.write_bytes(csv.encode("utf-8-sig"))
        self.assertEqual(summarize.baseline(path), 10.5)

    def test_reject_incomplete_or_corrupt_boot(self):
        path = self.log("bad", [(10, 11)] * 5, [summarize.CONTROL])
        lines = path.read_text().splitlines()
        for bad in (
            [],
            [lines[1]],
            [lines[2]],
            ["0,0,0,0,nan,10,5"],
            ["0,0,0,0,11,0,5"],
            ["0,0,0,1,11,10,5"],
            ["0,0,0,0,11,10,6"],
        ):
            with self.subTest(replacement=bad):
                path.write_text("\n".join(lines[:-1] + bad))
                with self.assertRaises(ValueError):
                    summarize.baseline(path)


if __name__ == "__main__":
    unittest.main()
