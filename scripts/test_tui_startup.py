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
