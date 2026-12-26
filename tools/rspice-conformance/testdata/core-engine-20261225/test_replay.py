"""Mutation checks for the core regression suite. No external tools required."""
import csv
import io
import json
import math
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import replay


def table(axis=(1, 2), volts=(.5, 1.), unit="V"):
    stream = io.StringIO()
    write = csv.writer(stream).writerow
    write(["V1", "V(OUT)"])
    for row in zip(axis, volts):
        write(row)
    write(["# RSpiceTableLayoutV2", json.dumps({"columns": [
        {"name": "V1", "quantity": "voltage", "unit": None},
        {"name": "V(OUT)", "quantity": "voltage", "unit": unit},
    ]})])
    stream.seek(0)
    return stream


class Controls(unittest.TestCase):
    def test_exact_inventory(self):
        items = replay.checked_cases(replay.cases())
        renamed = [("renamed", *items[0][1:]), *items[1:]]
        for bad in [items[:-1], items + items[:1], items[1:] + items[1:2], renamed]:
            with self.assertRaises(ValueError):
                replay.checked_cases(bad)

    def test_missing_and_extra_points(self):
        replay.read_table("02_reuse", table())
        for axis in [(1,), (1, 1), (2, 1), (1, 2, 3)]:
            with self.assertRaises(ValueError):
                replay.read_table("02_reuse", table(axis, (.5, 1, 1.5)))

    def test_metadata_and_nonfinite_values(self):
        for bad in [table(unit="A"), table(volts=(math.nan, 1)), table(volts=(.5, math.inf))]:
            with self.assertRaises(ValueError):
                replay.read_table("02_reuse", bad)

    def test_diagnostics_are_specific(self):
        failure = SimpleNamespace(returncode=1, stderr="Error: Source not found: VMISSING")
        self.assertTrue(replay.rejected("12_missing_restart", failure))
        self.assertFalse(replay.rejected("11_overflow", failure))
        failure.stderr = "Error: Source 'I1' has a non-finite effective DC value"
        self.assertTrue(replay.rejected("11_static", failure))
        failure.returncode = -1
        self.assertFalse(replay.rejected("11_static", failure))

    def test_full_cycle_slip_with_perfect_energy(self):
        def orbit(cycles, n):
            return [{"time": math.tau * 1e-4 * j / n,
                     "V(A)": math.cos(math.tau * cycles * j / n),
                     "I(L1)": .001 * math.sin(math.tau * cycles * j / n)}
                    for j in range(n + 1)]
        replay.check_tank(orbit(100, 2000), .1)
        for bad in [orbit(99, 2000), orbit(100, 200)]:
            with self.assertRaises(ValueError):
                replay.check_tank(bad, .1)

    def test_spurious_rejection_fails_the_run(self):
        failure = SimpleNamespace(returncode=1, stderr="Error: unexpected refusal")
        with patch.object(replay, "simulate", return_value=(failure, [], {})), \
                patch("sys.argv", ["replay", __file__]), patch("sys.stdout", io.StringIO()):
            self.assertEqual(replay.main(), 1)


if __name__ == "__main__":
    unittest.main()
