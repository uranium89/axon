import hashlib
import json
from pathlib import Path
import unittest

import tui_startup as bench


class StartupTests(unittest.TestCase):
    def test_nearest_rank(self):
        result = bench.summary(list(range(30, 0, -1)))
        self.assertEqual([result[k] for k in ("p50", "p95", "p99")], [15, 29, 30])

    def test_first_frame_only(self):
        row = bench.LINE.rstrip().replace(b" ", b"")
        frame = row * 23 + b"\x1b[24;1Hfixture.txt | r0 | L1" + bench.END
        bench.validate(frame)
        for bad in (bench.END, frame[:-1], frame.replace(row, b"", 1),
                    frame.replace(b"fixture.txt", b""), bench.END + frame):
            with self.subTest(length=len(bad)), self.assertRaises(ValueError):
                bench.validate(bad)

    def test_recorded_distribution(self):
        root = Path(__file__).resolve().parents[1]
        data = json.loads((root / "docs/benchmarks/m0-tui-startup.json").read_text())
        times = [ns / 1e6 for ns in data["elapsed_ns"]]
        self.assertEqual(len(times), data["samples"])
        self.assertGreaterEqual(len(times), 30)
        self.assertEqual(bench.summary(times), data["summary_ms"])
        fixture = bench.LINE * (data["fixture_bytes"] // len(bench.LINE))
        self.assertEqual(len(fixture), data["fixture_bytes"])
        self.assertEqual(hashlib.sha256(fixture).hexdigest(), data["fixture_sha256"])


class PairedTests(unittest.TestCase):
    directory = Path(__file__).resolve().parents[1] / "docs/benchmarks"

    def test_pilot_distribution(self):
        data = json.loads((self.directory / "pilot-startup-b19ca2.json").read_text())
        self.assertEqual(len(data["elapsed_ns"]), 50)
        self.assertEqual(data["summary_ms"], bench.summary([n / 1e6 for n in data["elapsed_ns"]]))
        self.assertEqual(data["summary_ms"]["p95"], 26.122286)

    def test_interleaving(self):
        import startup_pair as pair

        self.assertEqual(pair.order(4), ["AB", "BA", "AB", "BA"])
        with self.assertRaises(ValueError):
            pair.summarize([("A", [1]), ("A", [2, 3]), ("B", [4])])

    def test_paired_reports(self):
        import startup_pair as pair

        baseline = json.loads((self.directory / "m0-tui-startup.json").read_text())
        for mode, width in [("startup", 1), ("cursor", 23), ("phases", 5)]:
            with self.subTest(mode=mode):
                report = json.loads((self.directory / f"pair-{mode}.json").read_text())
                self.assertEqual(report["mode"], mode)
                self.assertEqual(report["fixture_sha256"], baseline["fixture_sha256"])
                self.assertEqual(report["fixture_bytes"], baseline["fixture_bytes"])
                runs = report["runs_ns"]
                self.assertEqual("".join(k for k, _ in runs), "ABBA" * 30)
                self.assertTrue(all(len(v) == width for _, v in runs))
                self.assertEqual(pair.summarize(runs), report["summary_ms"])
                if mode == "cursor":
                    self.assertEqual(report["columns"], pair.COLUMNS)
                    for label in "AB":
                        times = [n / 1e6 for key, values in runs if key == label for n in values]
                        self.assertEqual(bench.summary(times), report["pooled_ms"][label])
