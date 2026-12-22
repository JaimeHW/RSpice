import copy
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

import check_native_census
import check_no_interpreter
from checked_tests import stream, verify


class Selection(unittest.TestCase):
    def setUp(self):
        self.artifacts = {Path("target/debug/deps/pkg-abc").resolve(): "pkg"}
        self.output = ["     Running unittests src/lib.rs (target/debug/deps/pkg-abc)",
                       "test model::one ... ok", "test model::two - should panic ... ok",
                       "test manual ... ignored, needs input",
                       "test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured;"]

    @patch("checked_tests.subprocess.check_output", return_value="model::one: test\nmodel::two: test\nmanual: test\n")
    def test_complete_or_fail_closed(self, _):
        verify(self.output, self.artifacts, {"pkg": ["model::", "two", "2"]}, [])
        for required, lines in [
            ({"pkg": ["missing"]}, self.output),
            ({"pkg": ["manual"]}, self.output),
            ({"pkg": ["1"]}, self.output),
            ({"pkg": [], "other": []}, self.output),
            ({"pkg": []}, self.output[:-1]),
            ({"pkg": []}, self.output + self.output),
            ({"pkg": []}, self.output[:1] + ["test result: ok. 0 passed; 0 failed; 0 ignored;"]),
            ({"pkg": []}, self.output[:2] + self.output[1:2] + self.output[3:]),
        ]:
            with self.subTest(required=required, output=lines), self.assertRaises(ValueError):
                verify(lines, self.artifacts, required, [])

    @patch("checked_tests.subprocess.check_output", return_value="model::panic: test\n")
    def test_serial_uncaptured_panic(self, _):
        lines = [self.output[0], "test model::panic - should panic ... ", "panic details", "ok",
                 "test result: ok. 1 passed; 0 failed; 0 ignored;"]
        verify(lines, self.artifacts, {"pkg": ["model::panic"]}, ["--nocapture", "--test-threads=1"])

    @patch("checked_tests.subprocess.check_output", return_value="later: test\n")
    def test_no_fail_fast_finishes_later_executables(self, discovery):
        self.artifacts[Path("target/debug/deps/next").resolve()] = "next"
        later = ["     Running unittests src/lib.rs (target/debug/deps/next)",
                 "test later ... ok", "test result: ok. 1 passed; 0 failed; 0 ignored;"]
        required = {"pkg": [], "next": []}

        def failed_cargo():
            yield self.output[0]
            yield "test result: FAILED. 0 passed; 1 failed; 0 ignored;"
            yield from later
            raise subprocess.CalledProcessError(101, "cargo")

        with self.assertRaises(subprocess.CalledProcessError) as failed:
            verify(failed_cargo(), self.artifacts, required, [])
        self.assertEqual(failed.exception.returncode, 101)
        discovery.assert_called_once()
        with self.assertRaisesRegex(ValueError, "pkg: completed tests differ"):
            verify(self.output + later, self.artifacts, required, [])
        self.assertEqual(discovery.call_count, 3)

    def test_nonzero_after_passing_subtotal(self):
        with self.assertRaises(subprocess.CalledProcessError):
            list(stream([sys.executable, "-c", f"print({self.output[-1]!r}); exit(7)"], {}))


class Census(unittest.TestCase):
    def test_only_a_runtime_evaluation_is_an_interpreter(self):
        head = "== vm census: 2 sites, 9 evaluations (/target/debug/deps/{}-1a)\n"
        fold = "           4  compile: constant fold    a.rs:1:2  [main]\n"
        run = "           5  expr bytecode: no kernel  src/b.rs:3:4  [main]\n              | trace\n"
        own = run.replace("src/b.rs", "crates/core/tests/b.rs")
        interpreted = check_no_interpreter.interpreted
        self.assertEqual(interpreted(head.format("sources") + fold + own), [])
        self.assertEqual(interpreted(head.format("rspice_core_base") + run), [])
        self.assertEqual(interpreted(head.format("sources") + fold + run),
                         ["sources-1a: 5 expr bytecode: no kernel src/b.rs:3:4 [main]"])
        with self.assertRaises(ValueError):
            interpreted("")

    def test_exact_device_pairs(self):
        devices = [{"package_name": n, "module_name": n, "folder_name": n} for n in "ab"]
        def check(data):
            check_native_census.check(data, devices, test="jit", arch="x86_64", host="linux")

        records = [{"schema": "rspice-native-shipped-census", "schema_version": 1,
                    "architecture": "x86_64", "os": "linux", "required_feature": "native",
                    "event": "inventory", "test": "jit", "debug_assertions": False,
                    "declared": ["a", "b"], "selected": ["a", "b"]}]
        for n in "ab":
            records.extend([{"event": "started", "model": n, "package": n, "module": n, "variant": n},
                            {"event": "finished", "model": n, "status": "passed"}])
        records.append({"event": "summary", "test": "jit", "complete": True, "declared_count": 2,
                        "attempted": 2, "passed": 2, "failed": 0, "failed_models": []})
        check(records)
        for i, edits in [(0, {"architecture": "wrong"}), (0, {"test": "other"}),
                         (0, {"debug_assertions": True}), (3, {"package": "extra"}),
                         (3, {"package": "a", "module": "a", "variant": "a"}),
                         (2, {"status": "failed"}), (4, {"model": "a"}), (-1, {"complete": False})]:
            changed = copy.deepcopy(records)
            changed[i].update(edits)
            with self.assertRaises(ValueError):
                check(changed)
        for malformed in (records[:-1], records + records, [{}] * len(records)):
            with self.assertRaises((KeyError, ValueError)):
                check(malformed)


if __name__ == "__main__":
    unittest.main()
