"""Tests for check_model_licenses.py."""

import tempfile
import unittest
from pathlib import Path

import check_model_licenses as check


class ModelLicenseTests(unittest.TestCase):
    def tree(self) -> Path:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        models = Path(folder.name) / "models"
        (models / "veriloga" / "good").mkdir(parents=True)
        (models / "veriloga" / "good" / "PROVENANCE.md").write_text("# Good\n\nLicense: BSD-3-Clause\n")
        (models / "spice").mkdir()
        (models / "spice" / "parts.lib").write_text("* free to use\n.model d1 d\n")
        return models

    def test_a_clean_tree_passes_both_checks(self):
        models = self.tree()
        self.assertEqual(check.provenance_gaps(models / "veriloga"), [])
        self.assertEqual(check.restricted_files(models), [])

    def test_a_release_without_a_licence_line_is_named(self):
        models = self.tree()
        (models / "veriloga" / "bare").mkdir()
        (models / "veriloga" / "quiet").mkdir()
        (models / "veriloga" / "quiet" / "PROVENANCE.md").write_text("Fetched from a vendor.\n")
        gaps = check.provenance_gaps(models / "veriloga")
        self.assertEqual(len(gaps), 2)
        self.assertIn("veriloga/bare/ has no PROVENANCE.md", gaps[0])
        self.assertIn("veriloga/quiet/PROVENANCE.md", gaps[1])

    def test_non_commercial_or_no_derivatives_terms_anywhere_are_named(self):
        models = self.tree()
        (models / "spice" / "nc.lib").write_text("* line one\n* Licensed CC BY-NC 4.0\n")
        (models / "veriloga" / "good" / "notes.txt").write_text("NoDerivatives apply\n")
        hits = check.restricted_files(models)
        self.assertEqual(len(hits), 2)
        self.assertTrue(hits[0].startswith("models/spice/nc.lib:2 "))
        self.assertTrue(hits[1].startswith("models/veriloga/good/notes.txt:1 "))


if __name__ == "__main__":
    unittest.main()
