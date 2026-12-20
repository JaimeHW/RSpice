"""Negative controls for the CLI qualification harness. No executable required."""

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

from cli_release import ARCHIVE_IDS, IDS
from cli_release.signals import table
from cli_release.reports import junit, summary, tap, validate_shape
from cli_release.runner import (CAPTURE_LIMIT, Case, Suite, catalog_names, decode, execute,
                                validate_inventory, version)


class EvidenceTests(unittest.TestCase):
    def test_archive_environment_and_manifest(self):
        from unittest.mock import patch

        self.assertEqual(len(ARCHIVE_IDS), 85)
        self.assertEqual(sorted(set(ARCHIVE_IDS)), list(ARCHIVE_IDS))
        names = catalog_names()
        self.assertIn("bsimsoi_va", names)
        self.assertTrue(any(name.startswith("bsimsoi__") for name in names))
        injected = {key: "developer tools" for key in (
            "PATH", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH", "RSPICE_CONFIG", "CARGO_HOME"
        )}
        with tempfile.TemporaryDirectory(prefix="archive test ") as scratch, patch.dict(os.environ, injected):
            suite = Suite(Path(sys.executable), Path(scratch), "catalog", {}, packaged=True)
            self.assertFalse(any(value in suite.env.values() for value in injected.values()))
            self.assertEqual(suite.env["HOME"], scratch)
            self.assertTrue(suite.enabled("catalog"))
            self.assertFalse(suite.enabled("sweep_perf"))
            with self.assertRaisesRegex(ValueError, "undeclared archive"):
                with suite.case("sweep_perf"):
                    self.fail("source-only case executed")

    def test_case_coverage(self):
        cases = [{"name": name, "id": code, "passed": True,
                  "commands": [{"expected": [3], "exit": 3}]} for name, code in IDS.items()]
        validate_inventory(dict(cases=cases, passed=True))
        for bad in ([], cases[1:], cases[:-1] + cases[:1], cases + cases[:1],
                    [{**cases[0], "name": "new"}, *cases[1:]]):
            with self.assertRaises(ValueError):
                validate_inventory(dict(cases=bad, passed=True))
        for command in ([], [{"expected": [3], "exit": 0}], [{"expected": [3], "exit": 70}]):
            cases[0]["commands"] = command
            with self.assertRaises(ValueError):
                validate_inventory(dict(cases=cases, passed=True))

    def test_strict_json(self):
        for broken in ("", "{}", "[]", "truncated", '{"x":false,"x":true}', '{"x":NaN}',
                       '{"x":1e500}', '{"passed":true} extra', '{"x":1}\n{"y":2}'):
            with self.assertRaises(ValueError):
                decode(broken)

    def test_reports_must_contain_named_failures(self):
        xml = ('<testsuites tests="2" failures="2"><testsuite tests="2" failures="2">'
               '<testcase classname="a" name="simulation"><failure/></testcase>'
               '<testcase classname="a" name="VMAX"><failure/></testcase>'
               '</testsuite></testsuites>')
        args = {"checks": [("VMAX", False)], "failed_runs": 1}
        junit(xml, **args)
        for bad in (xml[:-1], '<testsuites tests="0" failures="0"/>', xml.replace("VMAX", "other"),
                    xml.replace("VMAX", "simulation"), xml.replace("<failure/>", "", 1),
                    xml.replace('tests="2"', 'tests="1"')):
            with self.assertRaises(ValueError):
                junit(bad, **args)
        with self.assertRaises(ValueError):
            junit(xml, invocation="new", **args)
        plan = "TAP version 13\n1..2\nnot ok 1 - run\nnot ok 2 - VMAX\n"
        tap(plan, "VMAX")
        for bad in (plan.replace("1..2", "1..0"), plan.replace("not ok 2", "ok 2"),
                    plan.replace("VMAX", "changed"), plan.replace("ok 2", "ok 1"),
                    plan + "  ---\n", plan + "Bail out!\n"):
            with self.assertRaises(ValueError):
                tap(bad, "VMAX")

    def test_required_checks_and_identity(self):
        suite = Suite(Path(sys.executable), Path("."), "lean", {})
        suite.tool = version("rspice 0.1.0 (test-target, debug build, commit " + "1" * 40 + ")")
        case = Case(suite, Path("."), {"commands": [{}]})
        case.code = 3
        doc = dict(tool=suite.tool, run_id="new", netlist="test.cir", schema_version=6,
                   status="failed", passed=False, outputs=[], hdl_diagnostics=[],
                   assertions=[dict(name="rail", passed=False, error=None, level="error",
                                    target="V(out)", analysis="op", violations=[dict(extreme=1)])],
                   runs=[dict(name="test", passed=False, measurements=[
                       dict(name="VMAX", value=1, passed=True)])],
                   counts=dict(runs=1, passed_runs=0, failed_runs=1, outputs=0, measurements=1,
                               passed_measurements=1, failed_measurements=0,
                               assertions=1, failed_assertions=1))

        def verify(**changes):
            summary(case, "test.cir", [False], text=json.dumps(doc | changes),
                    assertions=[("op", "V(out)", 1)], measures=[("VMAX", 1, True)])

        verify()
        for changes in [dict(tool=suite.tool | {"commit": "2" * 40}), dict(run_id="old"),
                        dict(assertions=[]), dict(passed=True), dict(runs=[]),
                        dict(counts=doc["counts"] | {"failed_runs": 0}),
                        dict(runs=[doc["runs"][0] | {"measurements": []}]),
                        dict(runs=[doc["runs"][0] | {"passed": True}])]:
            with self.assertRaises(ValueError):
                verify(**changes)

    def test_waveforms_must_have_required_signals_and_coverage(self):
        text = "time,V(out)\n0,1\n1,2\n"
        names = ("time", "V(out)")
        self.assertEqual(table(text, names, 2), [(0, 1), (1, 2)])
        for bad in (text.replace("V(out)", "V(in)"), "time\n0\n1\n", text[:12],
                    text.replace("1,2", "1,"), text.replace("1,2", "0,2"),
                    text.replace("1,2", "1,NaN"), text + "2,2\n"):
            with self.assertRaises(ValueError):
                table(bad, names, 2)

    def test_wrong_typed_failures_do_not_count(self):
        from unittest.mock import patch

        suite = Suite(Path(sys.executable), Path("."), "lean", {})
        suite.tool = {"name": "rspice"}
        c = Case(suite, Path("."), {"commands": []})
        error = dict(category="verification", exit_code=3, code="test", message="failed rail")
        for i, change in enumerate([dict(category="usage"), dict(exit_code=2),
                                    dict(message="something else")]):
            payload = json.dumps(dict(error=error | change, schema_version=1, tool=suite.tool,
                                      run_id=str(i)))
            with patch("cli_release.runner.execute", return_value=(3, "", payload)):
                with self.assertRaises(ValueError):
                    c.invoke("run broken.cir", 3, reason="rail")

    def test_malformed_objects_do_not_abort_remaining_scenarios(self):
        with tempfile.TemporaryDirectory() as folder:
            suite = Suite(Path(sys.executable), Path(folder), "lean", {})
            suite.tool = {"name": "rspice"}
            with suite.case("version") as c:
                c.document('{"schema_version":1,"tool":42}')
            with suite.case("health") as c:
                value = decode('{"source":null}')
                value["source"].get("analysis_id")
            self.assertEqual([r["passed"] for r in suite.results], [False, False])
            self.assertTrue(all("failure" in r for r in suite.results))

    def test_summary_contract_rejects_wrong_types_and_versions(self):
        schema = {"type": "object", "required": ["version", "runs"], "properties": {
            "version": {"const": 7}, "runs": {"type": "array", "minItems": 1, "items": {
                "type": "object", "required": ["passed"], "properties": {"passed": {"type": "boolean"}}
            }}
        }}
        good = {"version": 7, "runs": [{"passed": False}]}
        validate_shape(good, schema)
        for bad in ({"version": 6}, {"runs": []}, {"runs": [None]}, {"runs": [{}]},
                    {"runs": [{"passed": 0}]}):
            with self.assertRaises(ValueError):
                validate_shape(good | bad, schema)

    def test_capture_is_bounded(self):
        with tempfile.TemporaryDirectory() as folder:
            with self.assertRaisesRegex(ValueError, "capture limit"):
                execute([sys.executable, "-c", f"print('a'*{CAPTURE_LIMIT})"], folder,
                        os.environ, "")


if __name__ == "__main__":
    unittest.main()
