"""Mutation checks for the RF regression harness. No simulator or third-party packages."""
import contextlib
import io
import tempfile
import unittest
from pathlib import Path

import replay


class ReplayTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        replay.root = Path(tmp.name)
        replay.results.clear()

    def test_missing_or_duplicate_id(self):
        path = replay.root / "manifest.tsv"
        rows = (replay.HERE / "checks.tsv").read_text().splitlines()
        for mutant in [rows[:-1], rows[:-1] + [rows[-2]]]:
            path.write_text("\n".join(mutant))
            with self.assertRaises(ValueError):
                replay.inventory(path)

    def test_later_phase_error_changes_verdict(self):
        for value, expected in ((-0.5j, True), (0.5j, False), (0.5, False)):
            replay.results.clear()
            with contextlib.redirect_stdout(io.StringIO()):
                replay.check("pac11 PAC Im upper sideband", [-0.5j, value], -0.5j)
            self.assertEqual(replay.results, {"R05": expected})

    def test_shift_missing_nonfinite_quadrature(self):
        for tail in ("", "10,0,0", "20,0,nan", "20,inf,0", "20,0,0\n30,0,0"):
            (replay.root / "bad.csv").write_text("offset,Re(H),Im(H)\n10,0,0\n"+tail)
            with self.assertRaises(ValueError):
                replay.series("bad", "H", [10, 20])

    def test_input_noise_has_voltage_amplitude_units(self):
        import csv
        import json
        with (replay.root / "bad.csv").open("w", newline="") as out:
            csv.writer(out).writerow(["# RSpiceTableLayoutV2", json.dumps(
                {"columns": [{"name": "inoise_spectrum", "unit": "V^2/Hz"}]})])
        with self.assertRaises(ValueError):
            replay.require_units("bad", {"inoise_spectrum": "V/sqrt(Hz)"})

    def test_manifest_drift_and_duplicate_results(self):
        with self.assertRaises(ValueError):
            replay.check("rc pole (rad/s)", -1, -1)
        with contextlib.redirect_stdout(io.StringIO()):
            replay.check("rc pole (rad/s)", -1000, -1000)
            with self.assertRaises(ValueError):
                replay.check("rc pole (rad/s)", -1000, -1000)


if __name__ == "__main__":
    unittest.main()
