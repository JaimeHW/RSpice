"""Run with python -m unittest discover -s tools/release -p test_cli_benchmark.py."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from cli_release.benchmark import measure, summarize, trials


class BenchmarkTests(unittest.TestCase):
    def test_observe_process_and_preserve_streams(self):
        with tempfile.TemporaryDirectory(prefix="two words ") as name:
            root = Path(name)
            command = [sys.executable, "-c",
                       "import sys; print('out'); print('err', file=sys.stderr); sys.exit(3)"]
            row = measure(command, root, root / "out", root / "err")
            self.assertEqual(row["returncode"], 3)
            self.assertGreater(row["wall_s"], 0)
            self.assertGreater(row["peak_rss_bytes"], 0)
            for stream in ["out", "err"]:
                self.assertEqual((root / stream).read_text().strip(), stream)
            with self.assertRaises(subprocess.TimeoutExpired):
                measure([sys.executable, "-c", "import time; time.sleep(10)"],
                        root, root / "out", root / "err", timeout=.05)

    def test_balanced_repetitions(self):
        with self.assertRaises(ValueError):
            list(trials(4))
        with self.assertRaises(ValueError):
            summarize([])
        order = list(trials(5))
        self.assertEqual(len(order), 12)
        self.assertEqual(order[:4], [(0, "baseline"), (0, "candidate"),
                                     (1, "candidate"), (1, "baseline")])
        for label in ("baseline", "candidate"):
            rows = [dict(wall_s=i, peak_rss_bytes=i * 10)
                    for i, name in order if i and name == label]
            result = summarize(rows)
            self.assertEqual(result["median_s"], 3)
            self.assertEqual(result["peak_rss_bytes"], 50)
            self.assertEqual(result["median_rss_bytes"], 30)


if __name__ == "__main__":
    unittest.main()
