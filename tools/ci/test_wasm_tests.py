"""Selection and completion checks for the WebAssembly runner."""

import unittest
from unittest.mock import patch

import wasm_tests as wasm


class WasmTests(unittest.TestCase):
    def test_core_annotations_reconcile_discovery_including_nested_modules(self):
        self.assertIn("gp_phase_regimes::static_private::gp_exact_phase_retains_a_small_reverse_charge_mode_at_private_dc_bias",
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
