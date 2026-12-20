"""Mutation tests for the engine replay, independent of the simulator build."""
import csv
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import replay


class ReplayMutations(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.work = Path(scratch.name)
        self.summary = {"passed": True, "runs": [
            {"passed": True, "analyses": [{"status": "completed", "nonfinite": False}],
             "measurements": []}
        ]}

    def noise(self, *, unit="V/sqrt(Hz)", grid=(1, 2), value=replay.THERMAL):
        header = ["frequency", "onoise_spectrum", "inoise_spectrum"]
        columns = [dict(name=name, kind="real", quantity="voltage" if i else "frequency",
                        unit=unit if i else None) for i, name in enumerate(header)]
        with (self.work / "out.csv").open("w", newline="") as f:
            writer = csv.writer(f)
            writer.writerow(header)
            writer.writerows([frequency, value, value] for frequency in grid)
            writer.writerow(["# RSpiceTableLayoutV2", json.dumps(dict(analysis="noise", columns=columns)), ""])
        return replay.evaluate("bccnoise-ref", self.work, self.summary)

    def test_corrupt_column_or_row(self):
        self.assertTrue(all(check["ok"] for check in self.noise().values()))
        for mutation, reason in [
            (dict(grid=(1,)), "coordinates"),
            (dict(grid=(2, 1)), "coordinates"),
            (dict(value="NaN"), "nonfinite"),
            (dict(value="inf"), "nonfinite"),
            (dict(unit="V"), "wrong unit"),
        ]:
            with self.subTest(mutation=mutation), self.assertRaisesRegex(ValueError, reason):
                self.noise(**mutation)

    def test_dropped_measurement(self):
        rows = self.summary["runs"][0]["measurements"]
        for name, unit in [("INCR", None), ("MAXV", "V"), ("CHECK", None), ("SRC", None)]:
            rows.append(dict(name=name, unit=unit, value=1, passed=True, error=None))
        self.assertIn("SRC", replay.measurements(self.summary, "pulseR"))
        rows.pop()
        with self.assertRaisesRegex(ValueError, "missing.*measurement"):
            replay.measurements(self.summary, "pulseR")

    def test_wrong_polarity(self):
        for current, ok in [(-1e-9, True), (1e-9, False)]:
            (self.work / "out.csv").write_text(f"signal,value\nI(V1),{current}\nI(R2),1e-9\n")
            checks = replay.evaluate("condI", self.work, self.summary)
            self.assertEqual(checks["source"]["ok"], ok)
            self.assertTrue(checks["load"]["ok"])

    def test_incomplete_assertions(self):
        with patch.dict(replay.CHECKS, noise="asd_1 asd_2 extra"):
            with self.assertRaisesRegex(ValueError, "assertion coverage"):
                self.noise()

    def test_suppressed_case(self):
        fixtures = (replay.ROOT / "fixtures.txt").read_text()
        manifest = (replay.ROOT / "cases.tsv").read_text()
        replay.inputs()
        self.assertEqual(replay.STEPS_PS, (500, 37, 20, 13, 10, 5))
        (self.work / "cases.tsv").write_text(manifest)
        (self.work / "fixtures.txt").write_text(fixtures[fixtures.index("@@ ", 3):])
        with self.assertRaisesRegex(ValueError, "missing.*fixture"):
            replay.inputs(self.work)
        (self.work / "fixtures.txt").write_text(fixtures)
        (self.work / "cases.tsv").write_text(manifest[:manifest.index("R52")])
        with self.assertRaisesRegex(ValueError, "R01-R52"):
            replay.inputs(self.work)


if __name__ == "__main__":
    unittest.main()
