"""Selection and completion checks for the WebAssembly runner."""

from pathlib import Path
import shlex
import unittest
from unittest.mock import patch

import yaml

import wasm_tests as wasm


class WasmTests(unittest.TestCase):
    def test_routine_and_scheduled_browser_selections(self):
        workflows = Path(__file__).resolve().parents[2] / ".github/workflows"

        def calls(workflow, job):
            data = yaml.load((workflows / workflow).read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
            spec = data["jobs"][job]
            rows = spec.get("strategy", {}).get("matrix", {}).get("suites", [""])
            selections = []
            for step in spec["steps"]:
                if "tools/ci/wasm_tests.py" not in step.get("run", ""):
                    continue
                env = {**spec.get("env", {}), **step.get("env", {})}
                browser = env.get("WASM_BINDGEN_USE_BROWSER") == "1"
                worker = env.get("WASM_BINDGEN_USE_DEDICATED_WORKER") == "1"
                self.assertFalse(browser and worker)
                if browser or worker:
                    self.assertTrue(env.get("GECKODRIVER"))
                mode = "worker" if worker else "window" if browser else "node"
                for row in rows:
                    words = shlex.split(step["run"].replace("${{ matrix.suites }}", row))
                    args = words[words.index("tools/ci/wasm_tests.py") + 1:]
                    selections.extend((target, mode, "--smoke" in args) for target in args if target != "--smoke")
            return selections

        routine = ("small_signal", "wasm_engine_numerics", "wasm_expression_kernels")
        self.assertCountEqual(calls("ci.yml", "wasm-tests"), [
            *((target, "worker", False) for target in routine),
            ("netlist", "worker", True), ("analyses", "worker", True),
            ("rspice-cloud-client", "window", False), ("browser_store", "window", False),
            ("browser_projects", "window", False),
            ("browser_clock", "window", False), ("browser_clock", "worker", False),
            ("browser_results_store", "worker", False), ("browser_worker_transport", "node", False),
        ])
        self.assertCountEqual(calls("nightly-qualification.yml", "wasm-core"),
                              [(target, "worker", False) for target in wasm.CORE if target not in routine])
        self.assertEqual(calls("nightly-qualification.yml", "browser-jit-shipped-sources"),
                         [("shipped_source_jit", "node", False)])

    def test_core_build_uses_release_worker_features(self):
        row = ('{"reason":"compiler-artifact","profile":{"test":true},'
               '"target":{"name":"netlist"},"executable":"tests.wasm"}')
        with patch("subprocess.check_output", return_value=row) as cargo:
            self.assertEqual(wasm.build("netlist"), "tests.wasm")
        command = cargo.call_args.args[0]
        for flag in ("--locked", "--release", "--no-default-features", "--no-run"):
            self.assertIn(flag, command)
        self.assertEqual(command[command.index("--features") + 1], "veriloga-wasm-jit")
        self.assertEqual(command[command.index("--target") + 1], "wasm32-unknown-unknown")

    def test_core_annotations_reconcile_discovery_including_nested_modules(self):
        self.assertIn("gp_phase_regimes::static_private::gp_excess_phase_retains_a_small_reverse_charge_mode_at_private_dc_bias",
                      wasm.core_annotations("small_signal"))
        for target in wasm.CORE:
            with self.subTest(target=target):
                names = wasm.core_annotations(target)
                listing = "".join(f"{name}: test\n" for name in names)
                self.assertEqual(wasm.select(target, listing, False), set(names))
                if target in wasm.SMOKE:
                    self.assertEqual(wasm.select(target, listing, True), {wasm.SMOKE[target]})
                with self.assertRaises(ValueError):
                    wasm.select(target, listing.split("\n", 1)[1], False)

    def test_runner_must_discover_the_required_tests_once(self):
        for listing in ("", "one: test\none: test\n", "other: test\n", "one: test\ntwo: test\n"):
            with patch.object(wasm, "core_annotations", return_value=["one"]), self.assertRaises(ValueError):
                wasm.select("netlist", listing, False)
        with self.assertRaises(ValueError):
            wasm.select("browser_clock", "other: test\n", False)

    def test_results_must_be_complete_and_only_skip_known_manual_cases(self):
        selected = {"one", "two"}
        result = ("test one ... ok\ntest two ... ignored, storage stress\n"
                  "test result: ok. 1 passed; 0 failed; 1 ignored; 0 filtered out; finished in 0.01s\n")
        wasm.verify(selected, result, {"two"})
        for invalid in (result.split("test result")[0], result.replace("one", "other"),
                        result.replace("1 passed", "2 passed"), result.replace("0 failed", "1 failed"),
                        result.replace("test one ... ok\n", ""), "test one ... ok\n" + result):
            with self.assertRaises(ValueError):
                wasm.verify(selected, invalid, {"two"})
        with self.assertRaises(ValueError):
            wasm.verify(selected, result, set())

    def test_build_rejects_stale_or_ambiguous_executables(self):
        row = ('{"reason":"compiler-artifact","profile":{"test":true},'
               '"target":{"name":"analyses"},"executable":"tests.wasm"}\n')
        for selection in (row + row, row.replace("analyses", "another")):
            with patch("subprocess.check_output", return_value=selection), self.assertRaises(ValueError):
                wasm.build("analyses")


if __name__ == "__main__":
    unittest.main()
