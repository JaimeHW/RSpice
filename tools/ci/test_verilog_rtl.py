import copy
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

import verilog_rtl as rtl


def sha(data):
    return hashlib.sha256(data).hexdigest()


class RtlReplay(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.path = root / "manifest.json"
        self.dest = root / "work"
        inputs = {"pkg.sv": b'`include "width.svh"\npackage p; endpackage',
                  "inc/width.svh": b"`define WIDTH 8",
                  "tb.sv": b"module tb; import p::*; endmodule", "init.mem": b"01"}
        for name, data in inputs.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_bytes(data)
        prop = dict(scope="tb.dut", file="tb.sv", line=12, label="full_write", kind="concurrent",
                    clock="dut.clk", edge="posedge", samples=5, disabled=1, vacuous=2,
                    attempts=2, passed=2, failed=0, pending=0, canceled=0)
        self.spec = dict(schema=1, sources=["pkg.sv", "tb.sv"], parameters={"Width": 8},
                         sha256={n: sha(data) for n, data in inputs.items()}, seed=2**64-1,
                         include_dirs=["inc"], defines=["ENABLE=1"], top="tb", end_tick=9,
                         expected=["0 0", "1 1", "END 2"],
                         checks=dict(properties=[prop], mutations=[["flip", 1, 1, "0"]]))
        self.proc = subprocess.CompletedProcess([], 0, "0 0\n1 1\nEND 2\nTestbench tb completed in 0.1s.\n", "")
        self.report = dict(schema="rspice.hdl.summary", schema_version=1, top="tb", seed=2**64-1,
                           sources=["pkg.sv", "tb.sv"], end_tick=9, end="finish", finish_level=0,
                           passed=True, accepted=True, status="passed", error=None, hdl_failures=0,
                           hdl_diagnostics=[], omitted_hdl=dict(records=0, errors=0, fatals=0),
                           hdl_output={k: dict(dropped_bytes=0, dropped_records=0)
                                       for k in ("diagnostics", "transcript")},
                           analyses=[dict(status="completed", kind="hdl", nonfinite=False, hdl_failures=0)],
                           properties=[prop.copy()])

    def save(self):
        raw = json.dumps(self.spec).encode()
        self.path.write_bytes(raw)
        return sha(raw)

    def test_only_sealed_inputs_in_declared_order(self):
        (self.path.parent / "other.sv").write_bytes(b"")
        spec = rtl.stage(self.path, self.save(), self.dest)
        self.assertEqual(spec, self.spec)
        self.assertFalse((self.dest / "other.sv").exists())
        for name in spec["sha256"]:
            self.assertEqual((self.dest / name).read_bytes(), (self.path.parent / name).read_bytes())

    def test_missing_edited_or_unsealed(self):
        seal = self.save()
        self.spec["sources"].reverse()
        self.save()
        with self.assertRaisesRegex(ValueError, "checksum"):
            rtl.stage(self.path, seal, self.dest)
        self.spec["sources"].append("extra.sv")
        with self.assertRaisesRegex(ValueError, "sources"):
            rtl.stage(self.path, self.save(), self.dest)
        self.spec["sources"].pop()
        (self.path.parent / "tb.sv").write_bytes(b"module tb; endmodule")
        with self.assertRaisesRegex(ValueError, "checksum"):
            rtl.stage(self.path, self.save(), self.dest / "stub")
        (self.path.parent / "inc/width.svh").unlink()
        with self.assertRaises(FileNotFoundError):
            rtl.stage(self.path, self.save(), self.dest / "missing")

    def test_wrong_word_early_or_late_failure(self):
        rtl.check_run(self.spec, self.proc, self.report)
        for old, new in [("1 1", "1 0"), ("1 1\n", ""), ("END 2", "END 2\n$error")]:
            proc = copy.copy(self.proc)
            proc.stdout = proc.stdout.replace(old, new)
            with self.subTest(new=new), self.assertRaises(ValueError):
                rtl.check_run(self.spec, proc, self.report)
        self.spec["checks"]["mutations"][0][-1] = "1"
        with self.assertRaisesRegex(ValueError, "invalid mutation"):
            rtl.check_run(self.spec, self.proc, self.report)

    def test_removed_property_or_bad_accounting(self):
        for keys, value in [
            (["properties"], []), (["properties", 0, "attempts"], 0),
            (["properties", 0, "clock"], "other.clk"), (["properties", 0, "disabled"], True),
            (["properties", 0, "file"], "stub.sv"), (["hdl_output", "diagnostics", "dropped_bytes"], 1),
            (["analyses", 0, "nonfinite"], True), (["end_tick"], 8), (["hdl_failures"], 1),
        ]:
            report = copy.deepcopy(self.report)
            node = report
            for part in keys[:-1]:
                node = node[part]
            node[keys[-1]] = value
            with self.subTest(keys=keys), self.assertRaises(ValueError):
                rtl.check_run(self.spec, self.proc, report)

    def test_immediate_assumption_and_clocked_assumption(self):
        expected = self.spec["checks"]["properties"][0]
        actual = self.report["properties"][0]
        expected.update(kind="assume", edge=None, samples=3, disabled=0, vacuous=0,
                        attempts=3, passed=3)
        del expected["clock"]
        actual.update(expected, clock=None)
        rtl.check_run(self.spec, self.proc, self.report)
        actual.update(clock="tb.dut.clk")
        with self.assertRaises(ValueError):
            rtl.check_run(self.spec, self.proc, self.report)
        expected.update(clock="clk", edge="posedge")
        actual.update(edge="posedge")
        rtl.check_run(self.spec, self.proc, self.report)
        actual.update(clock=None)
        with self.assertRaises(ValueError):
            rtl.check_run(self.spec, self.proc, self.report)

    def test_negative_requires_exact_diagnostic_and_termination(self):
        error = dict(severity="error", scope="tb.dut", file="tb.sv", line=12, tick=7, text="overflow")
        checks = self.spec["checks"]
        checks.update(fault="full_write", diagnostics=[error], stderr=["overflow"])
        checks["properties"][0].update(failed=1, passed=1)
        self.report.update(passed=False, accepted=False, status="failed", hdl_failures=1,
                           hdl_diagnostics=[error.copy()], properties=copy.deepcopy(checks["properties"]))
        self.report["analyses"][0].update(status="failed", hdl_failures=1)
        proc = subprocess.CompletedProcess([], 3, "0 0\n1 1\nEND 2\n", "overflow\n")
        rtl.check_run(self.spec, proc, self.report)
        proc.returncode = 65
        with self.assertRaisesRegex(ValueError, "exit"):
            rtl.check_run(self.spec, proc, self.report)
        proc.returncode = 3
        self.report["hdl_diagnostics"][0]["tick"] = 8
        with self.assertRaisesRegex(ValueError, "tick"):
            rtl.check_run(self.spec, proc, self.report)


if __name__ == "__main__":
    unittest.main()
