import tempfile
import unittest
from pathlib import Path
from terminal_performance import distribution,write_fixture,ROW


class TerminalPerformanceTests(unittest.TestCase):
    def test_nearest_rank_percentiles(self):
        self.assertEqual(distribution(range(1,31)),{"min":1,"max":30,"p50":15,"p95":29,"p99":30})
        with self.assertRaises(RuntimeError):
            distribution([])

    def test_exact_utf8_fixture(self):
        with tempfile.TemporaryDirectory() as d:
            target=Path(d)/"fixture"
            for length in (0,len(ROW)*2+7):
                write_fixture(target,length)
                data=target.read_bytes()
                self.assertEqual(len(data),length)
                self.assertEqual(data.decode("utf-8").encode(),data)
                if length:
                    self.assertEqual(data,ROW*2+b" "*7)
