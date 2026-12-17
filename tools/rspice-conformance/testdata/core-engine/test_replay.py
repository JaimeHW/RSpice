"""Mutate a captured THD1 result without requiring a simulator installation."""
import unittest

from replay import fft, incomplete_fft


class ResumeTests(unittest.TestCase):
    def test_required_result(self):
        rows = [dict(status="complete", record_kind="bin", bin_index=i,
                     stop_time_s="0.002", magnitude="0") for i in range(513)]
        report = dict(passed=1, failed=0, measurements=[
            dict(name="THD1", value=-19.999999999999982, passed=True, error=None)])
        log = "  Measurement Results (FFT, 1):\n    THD1 = -2.000000e+01\n"
        self.assertAlmostEqual(fft(rows, report, 0, log, "resume")[0], -20)
        for table, data, code, output in (
            (rows, report, 0, log.split("THD1")[0]),
            (rows, report | {"measurements": []}, 0, log),
            (rows[:-1], report, 0, log),
            ([], report, 0, log),
            (rows, report, 81, log),
        ):
            with self.assertRaises(ValueError):
                fft(table, data, code, output, "resume")

    def test_incomplete_history_requires_specific_measurement_failure(self):
        rows = [dict(status="incomplete-history", record_kind="unavailable",
                     thd_db="", stop_time_s="0.002")]
        report = dict(passed=0, failed=1, measurements=[
            dict(name="THD1", value=None, raw_value=None, passed=False, error="incomplete-history")])
        with self.assertRaises(ValueError):
            fft(rows, report, 3, "", "resume")
        incomplete_fft(rows, report, 3, "")
        with self.assertRaises(ValueError):
            incomplete_fft(rows, report, 0, "")
        with self.assertRaises(ValueError):
            incomplete_fft(rows, report, 3, "THD1 = -2.000000e+02")
        with self.assertRaises(ValueError):
            incomplete_fft([], report, 3, "")
        report["measurements"][0]["error"] = "generic error"
        with self.assertRaises(ValueError):
            incomplete_fft(rows, report, 3, "")


if __name__ == "__main__":
    unittest.main()
