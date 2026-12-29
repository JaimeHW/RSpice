import ast
import importlib.util
import re
import runpy
import sys
import tempfile
import unittest

from pathlib import Path

import yaml
import workflow_results


ROOT = Path(__file__).resolve().parents[2]
_XYCE_EXCLUSION_FIXTURE = None

# The `veriloga`-gated rspice-core integration test files that no pull-request
# lane runs, each with the reason. Every other gated file must build into a
# target both Verilog-A steps of `ci.yml` name; see
# `CiConfigurationTests.test_veriloga_gated_core_suites_run_on_both_routes`.
VERILOGA_GATED_CORE_TEST_EXCLUSIONS = {
    "public_paths_snapshot": (
        "holds no test: it only names public paths, so a route would run "
        "nothing. Its Verilog-A paths are compiled by the all-features Clippy "
        "in ci.yml's native-feature-lint job."
    ),
}

# Core test files that are not gated on `veriloga` but that a route's steps run
# as well, by route feature. The default-feature core lane runs each of them
# already; the route runs it again because the feature changes what it
# measures.
VERILOGA_ROUTE_UNGATED_CORE_TEST_FILES = {
    "veriloga": {
        "expression_stack_safety": (
            "bounds the stack a deeply nested expression may take on a 1 MiB "
            "thread, and the feature deepens the elaboration frames beneath the "
            "parser. The shipped application carries the feature."
        ),
    },
    "veriloga-native": {
        "expression_stack_safety": (
            "sits in the veriloga folder target both routes run, and the "
            "native feature deepens the same elaboration frames beneath the "
            "parser."
        ),
    },
}

# The two routes a Verilog-A module can reach the solver through, and the steps
# that run the gated core suites on each. Both lower the same modules, so a
# suite passing on one says nothing about the other.
#
# Each route takes two cargo invocations, not one. The tri-family and
# generated-route suites need `veriloga-model-diode-cmc` compiled in, and that
# feature reroutes cards the other suites assert about through the generated
# device, so the two sets cannot share a feature list. A gated file may be
# named by either invocation; what is checked is the union.
VERILOGA_GATED_CORE_TEST_STEPS = (
    (
        "test-linux-veriloga",
        "veriloga",
        (
            "Test Verilog-A-gated core suites through the bytecode interpreter",
            "Test the tri-family and generated-route suites through the bytecode interpreter",
        ),
    ),
    (
        "test-linux-native",
        "veriloga-native",
        (
            "Test Verilog-A-gated core suites through the native JIT (Linux x64)",
            "Test the tri-family and generated-route suites through the native JIT (Linux x64)",
        ),
    ),
)

# `#[cfg(...)]` and `#![cfg(...)]`, but deliberately NOT the `cfg!(...)` macro:
# `qualification_baseline` records `cfg!(feature = "veriloga")` as a fact inside
# the baseline document and is not gated by it, so a scan that read the macro
# would demand a lane for a suite the feature makes fail.
_CFG_ATTRIBUTE = re.compile(r"#!?\[\s*cfg(?:_attr)?\s*\(")


def read_text(relative_path: str) -> str:
    return (ROOT / relative_path).read_text(encoding="utf-8")


def workflow_job_body(workflow: str, job: str) -> str:
    """The YAML of one workflow job, up to the next job's key."""
    body = workflow.split(f"\n  {job}:\n", 1)
    if len(body) != 2:
        raise AssertionError(f"workflow has no job named {job!r}")
    return re.split(r"\n  [a-z][a-z0-9-]*:", body[1], maxsplit=1)[0]


def workflow_step_body(job: str, name: str) -> str:
    steps = yaml.load(job, Loader=yaml.BaseLoader)["steps"]
    [command] = [step["run"] for step in steps if step.get("name") == name]
    return command


def workflows():
    # Preserve YAML 1.2 strings such as the 'on' key and the 'false' action input.
    for path in sorted((ROOT / ".github/workflows").glob("*.y*ml")):
        yield path.name, yaml.load(path.read_bytes(), Loader=yaml.BaseLoader)


def cfg_predicates(source: str) -> list[str]:
    """The predicate text of every `cfg` attribute in a Rust source file.

    Parentheses are balanced rather than matched with a regex, because the
    gates that matter are nested: `generated_route_parity` is gated on
    `all(feature = "veriloga", feature = "veriloga-model-diode-cmc")`, and a
    scan that only recognised the flat spelling would have missed it.
    """
    predicates = []
    for match in _CFG_ATTRIBUTE.finditer(source):
        depth = 1
        index = match.end()
        while index < len(source) and depth:
            if source[index] == "(":
                depth += 1
            elif source[index] == ")":
                depth -= 1
            index += 1
        predicates.append(source[match.end() : index - 1])
    return predicates


def targets_gated_on(directory: Path, feature: str) -> set[str]:
    """Integration targets in `directory` that a `cfg` attribute gates on `feature`."""
    wanted = re.compile(r'feature\s*=\s*"%s"' % re.escape(feature))
    return {
        path.stem
        for path in sorted(directory.glob("*.rs"))
        if any(
            wanted.search(predicate)
            for predicate in cfg_predicates(path.read_text(encoding="utf-8"))
        )
    }


_MOD_DECLARATION = re.compile(r"((?:[ \t]*#\[[^\n]*\n)*)[ \t]*(?:pub )?mod (\w+);")


def core_test_files() -> dict[str, tuple[str, str]]:
    """Every rspice-core integration test file: stem -> (target, cfg text).

    A top-level `tests/<stem>.rs` is its own target. A `tests/<folder>/main.rs`
    builds one target out of the files it declares as modules, and the
    attributes on a file's `mod` line gate it as an inner attribute would, so
    they are part of the text the scan reads. A `mod` with a `#[path]` is a
    shared helper, not a test file.
    """
    directory = ROOT / "crates" / "rspice-core" / "tests"
    files: dict[str, tuple[str, str]] = {}
    for path in sorted(directory.glob("*.rs")):
        files[path.stem] = (path.stem, path.read_text(encoding="utf-8"))
    for main in sorted(directory.glob("*/main.rs")):
        folder = main.parent
        for attributes, name in _MOD_DECLARATION.findall(main.read_text(encoding="utf-8")):
            if "#[path" in attributes:
                continue
            source = (folder / f"{name}.rs").read_text(encoding="utf-8")
            if name in files:
                raise AssertionError(f"core test file {name} is declared twice")
            files[name] = (folder.name, attributes + source)
    return files


def veriloga_gated_core_test_files() -> set[str]:
    """Every rspice-core integration test file `--features veriloga` switches on.

    Matched on the `cfg` predicate rather than the inner-attribute spelling: a
    file gated item by item, as `transient_checkpoint` is, links under the
    default feature set but runs a shorter suite there, which is exactly the
    silent coverage hole this scan exists to close.
    """
    wanted = re.compile(r'feature\s*=\s*"veriloga"')
    return {
        name
        for name, (_, text) in core_test_files().items()
        if any(wanted.search(predicate) for predicate in cfg_predicates(text))
    }


def contract_gated_veriloga_test_targets() -> set[str]:
    """rspice-veriloga integration targets gated on the contract-test feature.

    These exist only under `native-bytecode-contract-tests`, so no default
    `cargo test -p rspice-veriloga` links them at all.
    """
    return targets_gated_on(
        ROOT / "crates" / "rspice-veriloga" / "tests",
        "native-bytecode-contract-tests",
    )


def xyce_exclusion_fixture():
    global _XYCE_EXCLUSION_FIXTURE
    if _XYCE_EXCLUSION_FIXTURE is not None:
        return _XYCE_EXCLUSION_FIXTURE
    tool_path = ROOT / "tools/xyce/sync_upstream_exclusions.py"
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("sync_upstream_exclusions", tool_path)
    if spec is None or spec.loader is None:
        raise AssertionError(f"cannot load {tool_path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    exclusions = module.recover_exclusions(ROOT)
    manifest = ROOT / module.MANIFEST_RELATIVE_PATH
    promotions = module.parse_existing_promotions(manifest)
    expected = module.render_manifest(exclusions, promotions)
    _XYCE_EXCLUSION_FIXTURE = (module, exclusions, manifest, expected)
    return _XYCE_EXCLUSION_FIXTURE


class BrowserJitGateTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        spec = importlib.util.spec_from_file_location(
            "check_wasm_jit_browser", ROOT / "tools/ci/check_wasm_jit_browser.py"
        )
        assert spec is not None and spec.loader is not None
        cls.gate = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.gate)

    def test_worker_abi_matches_the_independent_release_contract(self) -> None:
        source = read_text("crates/rspice-veriloga/src/wasm_jit/mod.rs")
        version = re.search(r"pub const WASM_JIT_ABI_VERSION: u32 = (\d+);", source)
        self.assertIsNotNone(version)
        self.assertEqual(int(version.group(1)), self.gate.EXPECTED_WASM_JIT_ABI_VERSION)

    def test_independent_helper_fixture_uses_the_reviewed_abi(self) -> None:
        source = read_text("tools/ci/wasm_jit_abi_probe.mjs")
        version = re.search(r"const ABI = (\d+);", source)
        self.assertIsNotNone(version)
        self.assertEqual(int(version.group(1)), self.gate.EXPECTED_WASM_JIT_ABI_VERSION)

    def test_abi_fixture_uses_the_actual_source_and_immutable_worker_assets(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for folder, compressed in [(root, False), (root / "assets" / ("a" * 64), True)]:
                worker = folder / "simulation-worker.js"
                assets = self.gate.qualification_assets(worker)
                package = folder if compressed else folder / "pkg"
                self.assertEqual(assets, {
                    "bindings": package / "rspice-ui-worker.js",
                    "loader": folder / "wasm-loader.js",
                    "wasm": package / ("rspice-ui-worker_bg.wasm.gz" if compressed else "rspice-ui-worker_bg.wasm"),
                })
                for path in (worker, *assets.values()):
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(b"fixture")
                relative = worker.relative_to(root)
                self.assertEqual(self.gate.qualification_worker(root, str(relative)), relative)
                assets["wasm"].unlink()
                with self.assertRaisesRegex(ValueError, "qualification is missing"):
                    self.gate.qualification_worker(root, str(relative))
            with self.assertRaisesRegex(ValueError, "must stay inside"):
                self.gate.qualification_worker(root, "../simulation-worker.js")

    def test_only_finite_positive_measurements_can_qualify(self) -> None:
        for reported in (None, "", "invalid", "0", "-1", "NaN", "inf", "-inf"):
            with self.subTest(reported=reported), self.assertRaises(SystemExit):
                self.gate.read_nanoseconds_per_stamp(reported)
        self.assertEqual(self.gate.read_nanoseconds_per_stamp("123.5"), 123.5)


class CiConfigurationTests(unittest.TestCase):
    def test_shared_release_corpus_builds(self):
        for filename, producer, consumer in (
            ("component-package.yml", "corpus-build", "conformance"),
            ("nightly-qualification.yml", "conformance-build", "conformance-run"),
        ):
            with self.subTest(filename=filename):
                workflow = yaml.load(read_text(".github/workflows/" + filename), Loader=yaml.BaseLoader)
                jobs = workflow["jobs"]
                stage = jobs[producer]["steps"][-1]
                self.assertEqual(stage["uses"], "./.github/actions/corpus")
                run = jobs[consumer]
                self.assertEqual(run["needs"], producer)
                self.assertEqual(run["strategy"]["fail-fast"], "false")
                self.assertIn("CARGO_MANIFEST_DIR", str(run))
                self.assertIn("900000", str(run))
                if filename == "component-package.yml":
                    self.assertRegex(workflow["env"]["BUILDER_IMAGE"], r"@sha256:[0-9a-f]{64}$")
                    self.assertEqual(stage["with"]["builder"], "${{ env.BUILDER_IMAGE }}")
                    self.assertIn('"$BUILDER_IMAGE"', str(run))
                    self.assertNotIn("needs", jobs["core"])
                    self.assertCountEqual(run["strategy"]["matrix"]["suite"],
                                          ["iscas85", "paranoia", "panic_gate", "ngspice_regression"])
                else:
                    self.assertNotIn("builder", stage.get("with", {}))
                    self.assertCountEqual([r["suite"] for r in run["strategy"]["matrix"]["include"]],
                                          ["iscas85", "paranoia", "panic", "ngspice", "process-kits"])

    def test_veriloga_followup_ci_contract(self):
        ci = read_text(".github/workflows/ci.yml")
        nightly = read_text(".github/workflows/nightly-qualification.yml")
        native = workflow_job_body(ci, "test-linux-native")
        followup = workflow_job_body(nightly, "veriloga-followup")
        release = workflow_job_body(nightly, "release-build")
        self.assertIn("veriloga_audit.py --followup smoke", native)
        self.assertIn("veriloga_audit.py --followup full", followup)
        self.assertIn("veriloga_audit.py --dec16", followup)
        for route in ("cli", "vm", "native"):
            self.assertIn(f"target/followup-report/dec16-{route}.tsv", followup)
        self.assertIn("actions/setup-python@", release)
        self.assertIn("os: [ubuntu-latest, macos-latest, windows-latest]", release)
        for arguments in ("--sar", "--followup principal --followup-cli"):
            command = f"run: python tools/ci/veriloga_audit.py {arguments} target/release/rspice"
            self.assertIn(command + "${{ runner.os == 'Windows' && '.exe' || '' }}", release)
            step = release.split(command)[0].rsplit("- name:", 1)[1]
            self.assertNotIn("if:", step)

    def test_veriloga_release_capture_requires_all_raw_files_in_ordinal_order(self):
        import hashlib
        release = workflow_job_body(read_text(".github/workflows/nightly-qualification.yml"), "release-build")
        self.assertIn("--bin rspice-app --bin rspice", release)
        self.assertIn("rspice-app/generated-veriloga-catalog,rspice-cli/generated-veriloga-catalog", release)
        shipping, capture = release.split("- name: Build the capture tool separately")
        self.assertNotIn("rspice-conformance", shipping)
        self.assertIn("--no-default-features --features rspice-app/default,rspice-cli/default", capture)
        self.assertIn("--features rspice-conformance/veriloga-builtins --bin rspice-veriloga-golden", capture)
        self.assertIn('capture --out "${{ runner.temp }}/veriloga-golden"', release)
        self.assertRegex(release, r"veriloga_capture\.py [^\n]+\s+[a-f0-9]{64}\b")
        gate = runpy.run_path(str(ROOT / "tools/ci/veriloga_capture.py"))
        names = sorted(path.name for path in gate["FIXTURES"].glob("*.txt"))
        self.assertEqual(len(names), 60)
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            for name in reversed(names):
                (folder / name).write_bytes(name.encode() + b"\r\n")
            data = b"".join(name.encode() + b"\r\n" for name in names)
            self.assertEqual(gate["capture_sha256"](folder), hashlib.sha256(data).hexdigest())
            (folder / names[0]).rename(folder / "unknown.txt")
            with self.assertRaises(ValueError):
                gate["capture_sha256"](folder)
            (folder / "unknown.txt").unlink()
            with self.assertRaises(ValueError):
                gate["capture_sha256"](folder)

    def test_veriloga_audit_names_and_live_evidence(self):
        gate = runpy.run_path(str(ROOT / "tools/ci/veriloga_audit.py"))
        gate["check_inventory"]()
        self.assertEqual(set(gate["REVIEW"]), {
            "language", "mixed", "numerics", "digital", "workflow", "backends", "crosscheck",
        })
        self.assertTrue(all(gate["REVIEW"].values()))
        rows = [
            {"case": name, "status": "PASS", "observation": "measured 1.5 V"}
            for name in sorted(gate["NAMES"])
        ]
        check = gate["check_replay"]
        check(rows)
        for broken in (
            rows[1:],
            rows[:-1] + [rows[0]],
            rows[1:] + [dict(rows[0], case="unexpected")],
            rows[1:] + [dict(rows[0], status="FAIL")],
            rows[1:] + [dict(rows[0], status="SKIP")],
            rows[1:] + [dict(rows[0], status="GAP")],
            rows[1:] + [dict(rows[0], observation=" ")],
            rows[1:] + [dict(rows[0], observation="gain NaN")],
            rows[1:] + [dict(rows[0], observation="1.5-infJ")],
        ):
            with self.assertRaises(ValueError):
                check(broken)
        test = "#[test]\nfn example() {}\n"
        for source in ("", test + test, "#[ignore]\n" + test):
            with self.assertRaises(ValueError):
                gate["check_test"](source, "example")

    def test_dec16_requires_all_three_numerical_reports(self):
        gate = runpy.run_path(str(ROOT / "tools/ci/veriloga_audit.py"))
        cli = [dict(case=name, status="PASS", observed=", ".join(map(str, values)))
               for name, values in gate["DEC16_CLI"].items()]
        matrix = [dict(case=name, gate=value, status="pass", measured_V=str(voltage))
                  for key, (voltage,) in gate["DEC16_MATRIX"].items()
                  for name, value in [key.split("/gate=")]]
        check = gate["check_dec16"]
        check(cli, matrix, matrix)
        for rows in (cli[1:], cli + cli[:1], [dict(cli[0], case="other")] + cli[1:],
                     [dict(cli[0], status="SKIP")] + cli[1:],
                     [dict(cli[0], observed="0, 0")] + cli[1:],
                     [dict(cli[0], observed="5")] + cli[1:],
                     [dict(cli[0], observed="NaN, 0")] + cli[1:]):
            with self.assertRaises(ValueError):
                check(rows, matrix, matrix)
        for rows in (matrix[:-1], matrix + matrix[:1],
                     [dict(matrix[0], gate="2")] + matrix[1:],
                     [dict(matrix[0], measured_V="0")] + matrix[1:]):
            with self.assertRaises(ValueError):
                check(cli, rows, matrix)
            with self.assertRaises(ValueError):
                check(cli, matrix, rows)

    def test_veriloga_release_sar_requires_all_wires_and_exact_ticks(self):
        command = "python tools/ci/veriloga_audit.py --sar target/release/rspice"
        release = read_text(".github/workflows/nightly-qualification.yml").split("\n  release-build:", 1)[1]
        self.assertIn(f"run: {command}", release)
        gate = runpy.run_path(str(ROOT / "tools/ci/veriloga_audit.py"))
        lines = ["$timescale 1 ns $end", "$var wire 1 e eoc $end"]
        lines += [f"$var wire 1 n{i} b{i} $end" for i in range(8)]
        for index, code in enumerate(gate["staircase"]()):
            lines += [f"#{950 + 1000 * index}", "0e"]
            lines += [f"{(code >> bit) & 1}n{bit}" for bit in range(8)]
            lines.append("1e")
        text = "\n".join(lines)
        gate["check_vcd"](text)
        for old, new in [("#950", "#951"), ("0n0", "1n0"), ("b1", "b0")]:
            with self.assertRaises(ValueError):
                gate["check_vcd"](text.replace(old, new, 1))

    def test_xyce_upstream_exclusion_manifest_is_byte_exact_and_reproducible(self) -> None:
        module, _, manifest, expected = xyce_exclusion_fixture()
        module.verify_manifest_bytes(manifest, expected)

    def test_xyce_upstream_exclusion_check_rejects_noncanonical_bytes(self) -> None:
        module, _, _, expected = xyce_exclusion_fixture()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "manifest.tsv"
            for label, mutation in [
                ("crlf", expected.replace("\n", "\r\n")),
                (
                    "source-case substitution",
                    expected.replace(
                        "Netlists/ABM_FREQ/RC_data.cir",
                        "Netlists/ABM_FREQ/RC_Data.cir",
                        1,
                    ),
                ),
            ]:
                with self.subTest(mutation=label):
                    path.write_bytes(mutation.encode("utf-8"))
                    with self.assertRaisesRegex(RuntimeError, "byte-for-byte"):
                        module.verify_manifest_bytes(path, expected)

    def test_xyce_upstream_exclusion_report_digest_mismatch_fails_closed(self) -> None:
        module, exclusions, _, _ = xyce_exclusion_fixture()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "census.tsv"
            path.write_text("relative_path\tpassed\n", encoding="utf-8", newline="\n")
            with self.assertRaisesRegex(RuntimeError, "SHA-256"):
                module.parse_classification_report(path, exclusions)

    def test_xyce_upstream_exclusion_historical_baseline_is_an_exact_subset(self) -> None:
        module, _, _, _ = xyce_exclusion_fixture()
        current = {
            "netlists/old.cir": "historical_contract",
            "netlists/new.cir": "later_reviewed_contract",
        }
        module.validate_classification_baseline(
            current, {"netlists/old.cir": "historical_contract"}
        )

        with self.assertRaisesRegex(RuntimeError, "missing=1, changed=0"):
            module.validate_classification_baseline(
                {"netlists/new.cir": "later_reviewed_contract"},
                {"netlists/old.cir": "historical_contract"},
            )
        with self.assertRaisesRegex(RuntimeError, "missing=0, changed=1"):
            module.validate_classification_baseline(
                current, {"netlists/old.cir": "changed_contract"}
            )

    def test_github_actions_are_pinned_to_full_commit_shas(self) -> None:
        def check(value):
            if isinstance(value, list):
                for item in value:
                    check(item)
            elif isinstance(value, dict):
                action = value.get("uses", "")
                if action and not action.startswith("./"):
                    self.assertRegex(action, r"^[^@]+@[0-9a-f]{40}$")
                for item in value.values():
                    check(item)

        for path, workflow in workflows():
            with self.subTest(path=path):
                check(workflow)
        for path in (ROOT / ".github/actions").glob("*/action.y*ml"):
            check(yaml.load(path.read_bytes(), Loader=yaml.BaseLoader))

    def test_workflows_set_minimum_token_permissions(self) -> None:
        publish = {"packages", "id-token"}
        attest = {"attestations", "id-token"}
        allowed = {
            ("engine-component-release.yml", "publish"): publish,
            ("native-release.yml", "publish"): {"contents"},
            ("native-release.yml", "attest"): attest,
            ("nightly.yml", "attest"): attest,
        }
        for path, workflow in workflows():
            self.assertEqual(workflow["permissions"], {"contents": "read"}, path)
            for key, job in workflow["jobs"].items():
                with self.subTest(workflow=path, job=key):
                    permissions = job.get("permissions", workflow["permissions"])
                    self.assertIsInstance(permissions, dict)
                    for scope, value in permissions.items():
                        if value not in ("read", "none"):
                            self.assertEqual(value, "write")
                            self.assertIn(scope, allowed.get((path, key), set()))
                            self.assertFalse({"pull_request", "workflow_call"} & set(workflow["on"]))

    def test_rust_caches_key_on_the_dependency_build_and_save_only_from_main(self) -> None:
        action = yaml.load(read_text(".github/actions/rust/action.yml"), Loader=yaml.BaseLoader)
        setup, cache, bindgen = action["runs"]["steps"]
        self.assertIn("git hash-object --stdin", setup["run"])
        self.assertIn("rust-toolchain.toml", setup["run"])
        self.assertIn("Cargo.lock", bindgen["run"])
        self.assertEqual(cache["with"]["add-rust-environment-hash-key"], "false")
        self.assertIn("steps.deps.outputs.digest", cache["with"]["shared-key"])
        self.assertEqual(cache["with"]["save-if"],
                         "${{ github.ref == 'refs/heads/main' && github.event_name != 'pull_request' && inputs.save == 'true' }}")
        saved, read = set(), set()
        for path, workflow in workflows():
            for job in workflow["jobs"].values():
                for step in job.get("steps", []):
                    self.assertNotIn("Swatinem/rust-cache@", step.get("uses", ""), path)
                    if step.get("uses") != "./.github/actions/rust":
                        continue
                    options = step.get("with", {})
                    key = options.get("cache", "")
                    if not key:
                        continue
                    save = options.get("save", "true")
                    if save in ("false", "true"):
                        (read if save == "false" else saved).add(key)
                    else:
                        self.assertEqual(save, "${{ runner.arch == 'ARM64' }}")
                        self.assertEqual(key, "${{ runner.arch == 'ARM64' && 'mixed-corpus' || 'test-linux' }}")
                        saved.add("mixed-corpus")
                        read.add("test-linux")
        self.assertIn("test-linux", saved)
        self.assertFalse(read - saved, f"caches without a writer: {read - saved}")

    def test_yaml_rejects_unquoted_module_filters(self):
        for module in ("native::", "generated_veriloga_runtime::"):
            with self.assertRaises(yaml.YAMLError):
                yaml.load(f"run: cargo test {module} -- --exact", Loader=yaml.BaseLoader)

    def test_result_jobs_fail_closed(self):
        for path, workflow in workflows():
            if path not in ("ci.yml", "security.yml"):
                continue
            jobs = workflow["jobs"]
            result = jobs["result"]
            self.assertEqual(result["if"], "always()")
            self.assertEqual(set(result["needs"]), jobs.keys() - {"result"})
            for event in ("push", "pull_request"):
                needs = {}
                for name in result["needs"]:
                    review_skip = name == "dependency-review" and event == "push"
                    needs[name] = {"result": "skipped" if review_skip else "success"}
                    job = jobs[name]
                    if "strategy" in job:
                        rows = job["strategy"]["matrix"]["include"]
                        self.assertEqual(len(rows), len({row["label"] for row in rows}))
                        self.assertEqual(job["strategy"]["fail-fast"], "false")
                        outputs = {f"row{i}": row["label"] for i, row in enumerate(rows)}
                        self.assertEqual(job["outputs"].keys(), outputs.keys())
                        needs[name]["outputs"] = outputs
                workflow_results.verify(workflow, event, needs)
                for name in list(needs):
                    with self.subTest(path=path, job=name, event=event):
                        item = needs.pop(name)
                        with self.assertRaises(ValueError):
                            workflow_results.verify(workflow, event, needs)
                        for state in ("skipped", "cancelled", "failure", "success"):
                            if state != item["result"]:
                                with self.assertRaises(ValueError):
                                    workflow_results.verify(workflow, event, {**needs, name: {"result": state}})
                        if "outputs" in item:
                            missing = dict(item["outputs"])
                            missing.pop("row0")
                            with self.assertRaises(ValueError):
                                workflow_results.verify(workflow, event, {**needs, name: {**item, "outputs": missing}})
                        needs[name] = item

    def test_only_modifying_the_ci_guide_is_a_reduction_candidate(self):
        guide = {"filename": ".github/CI.md", "status": "modified"}
        self.assertEqual(workflow_results.proposed_scope([guide]), "guide only")
        for files in ([], [guide, guide], [{**guide, "status": "removed"}],
                      [{**guide, "status": "renamed", "previous_filename": "README.md"}]):
            self.assertEqual(workflow_results.proposed_scope(files), "full")
        for path in ("README.md", "Cargo.lock", ".github/workflows/ci.yml", "build.rs", "app/src/ui.rs"):
            self.assertEqual(workflow_results.proposed_scope([{**guide, "filename": path}]), "full")
        for event, payload in [("workflow_dispatch", {}), ("push", {"ref": "refs/tags/v1"}),
                               ("push", {"ref": "refs/heads/main", "before": "0" * 40})]:
            self.assertEqual(workflow_results.classify(event, payload, "a" * 40), "full")

    def test_native_failures_and_independent_assertions_are_isolated(self):
        jobs = dict(workflows())["ci.yml"]["jobs"]
        for key in ("test-windows", "test-aarch64-native"):
            steps = jobs[key]["steps"]
            for step in steps:
                self.assertLessEqual(sum(line.strip().startswith("cargo ") for line in
                                         step.get("run", "").splitlines()), 1)
            native = [step for step in steps if "rspice_veriloga=native::" in step.get("run", "")]
            self.assertEqual(len(native), 2)
            for step in native:
                self.assertIn("!cancelled()", step["if"])
                self.assertNotIn("continue-on-error", step)
        for key, prerequisite, labels in (
            ("test-linux-release", "toolchain", ["Oracle-free corpora"]),
            ("test-ui", "toolchain", ["Test generated Verilog-A GUI"]),
            ("wasm-ui-size", "workbench", ["Qualify browser engine", "Qualify browser cancellation"]),
        ):
            for label in labels:
                [step] = [s for s in jobs[key]["steps"] if s.get("name", "").startswith(label)]
                self.assertIn("!cancelled()", step["if"])
                self.assertIn(f"steps.{prerequisite}.outcome == 'success'", step["if"])

    def test_core_engine_regressions_are_required(self):
        jobs = dict(workflows())["ci.yml"]["jobs"]
        for job, marker, prerequisite in (
            ("quality", "core-engine-20261220/test_replay.py", "checkout"),
            ("quality", "core-engine-20261225/test_replay.py", "checkout"),
            ("test-linux", "--test core_engine --test core_engine_20261220 --test core_engine_20261225", "toolchain"),
            ("test-linux", "core-engine/replay.py target/debug/rspice", "engine-cli"),
            ("test-linux", "testdata/rf/replay.py target/debug/rspice", "engine-cli"),
            ("test-linux", "core-engine-20261220/replay.py target/debug/rspice", "engine-cli"),
            ("test-linux", "core-engine-20261225/replay.py target/debug/rspice", "engine-cli"),
        ):
            [step] = [s for s in jobs[job]["steps"] if marker in s.get("run", "")]
            self.assertIn("!cancelled()", step["if"])
            self.assertIn(f"steps.{prerequisite}.outcome == 'success'", step["if"])
            self.assertNotIn("continue-on-error", step)
        [upload] = [s for s in jobs["test-linux"]["steps"]
                    if s.get("with", {}).get("name") == "core-engine-replays"]
        self.assertIn("!cancelled()", upload["if"])
        self.assertEqual(upload["with"]["if-no-files-found"], "error")

    def test_native_census_checks_the_requested_test(self):
        import shlex
        doc = dict(workflows())["nightly-qualification.yml"]["jobs"]
        checked = set()
        for step in doc["veriloga-corpus"]["steps"]:
            command = step.get("run", "")
            if "check_native_census.py" not in command:
                continue
            args = shlex.split(command)
            [test] = args[args.index("tools/ci/check_native_census.py") + 1:]
            self.assertEqual(test, args[args.index("--") - 1])
            checked.add(test)
        self.assertEqual(checked, {"native_x64_shipped_model_devices_run_without_interpreter_fallback",
                                   "native_x64_shipped_model_finite_entries_match_bytecode_reference"})

    def test_cargo_members_and_format_combinations(self):
        import json
        import shlex
        import subprocess
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT))
        packages = {p["name"]: p for p in metadata["packages"]}
        ui = {name for name in packages if name == "rspice-app" or name.startswith("rspice-app-")}
        core = {"rspice-core", "rspice-core-base", "rspice-core-devices", "rspice-core-netlist"}
        docs = dict(workflows())
        jobs = docs["ci.yml"]["jobs"]
        groups = docs["coverage.yml"]["jobs"]["rust-coverage"]["strategy"]["matrix"]["include"]
        commands = {g["group"]: shlex.split(g["packages"]) for g in groups}

        def values(command, flag):
            return {command[i + 1] for i, word in enumerate(command) if word == flag}

        self.assertEqual(values(commands["core"], "-p"), core)
        self.assertTrue({"--lib", "--tests"} <= set(commands["core"]))
        self.assertEqual(values(commands["ui"], "-p"), ui)
        exclusions = core | ui | {"rspice-conformance", "rspice-veriloga-model*"}
        self.assertEqual(values(commands["libraries"], "--exclude"), exclusions)
        for key in ("test-ui", "test-windows", "check-macos-desktop", "wasm", "test-libraries"):
            all_commands = " ".join(step.get("run", "") for step in jobs[key]["steps"])
            args = shlex.split(all_commands)
            if key == "test-libraries":
                self.assertEqual(values(args, "--exclude"), exclusions)
            else:
                self.assertEqual({p for p in values(args, "-p") if p.startswith("rspice-app")}, ui)
        commands = jobs["format-features"]["steps"][-1]["run"].splitlines()
        tested = {arg for command in commands for arg in values(shlex.split(command), "--features")}
        indirect = {"project-results", "result-validation-observation", "test-support"}
        self.assertEqual({name for combo in tested for name in combo.split(",")},
                         set(packages["rspice-formats"]["features"]) - indirect)
        self.assertEqual({combo for combo in tested if "," in combo},
                         {"native-bundle,result-waveform", "result-digital,fst", "result-waveform,fst"})

    def test_no_shipping_crate_depends_on_the_conformance_crate(self) -> None:
        """Nothing a user installs may depend on rspice-conformance.

        The suites live outside rspice-core so the compiler enforces that they
        see only its public API — a suite able to assert on private state
        passes while the simulator a user gets regresses. A single
        `rspice-conformance = { path = ... }` line in a shipping crate would
        quietly undo that, and drag a test harness into a shipped binary.

        rspice-bench is deliberately exempt: it is a benchmark rig, not a
        product, and the Verilog-A stamp bench and golden-fingerprint capture
        live with that suite rather than inside the library they measure.
        """
        shipping = (
            "rspice-cli",
            "rspice-app",
            "rspice-app-state",
            "rspice-app-services",
            "rspice-app-runs",
            "rspice-app-workbench",
            "rspice-app-sheets",
            "rspice-app-settings",
            "rspice-app-results",
            "rspice-app-hardcopy",
            "rspice-app-publish",
            "rspice-app-cloud",
            "rspice-app-models",
            "rspice-app-simulate",
            "rspice-app-code",
            "rspice-app-project",
            "rspice-app-design",
            "rspice-core",
            "rspice-core-base",
            "rspice-core-netlist",
            "rspice-core-devices",
            "rspice-publication-contract",
            "rspice-fonts",
        )
        offenders = []
        for crate in shipping:
            manifest = ROOT / "crates" / crate / "Cargo.toml"
            if not manifest.exists():
                continue
            text = manifest.read_text(encoding="utf-8", errors="ignore")
            # Ignore prose in comments; only a real dependency entry counts.
            if any(
                re.match(r"\s*rspice-conformance\s*(=|\.)", line)
                for line in text.splitlines()
            ):
                offenders.append(crate)

        self.assertEqual(
            offenders,
            [],
            "these shipping crates depend on rspice-conformance: " + ", ".join(offenders),
        )

    def test_conformance_crate_forwards_core_features_it_branches_on(self) -> None:
        """Every `feature = "x"` the suites test must be declared here too.

        The suites branch on rspice-core features to decide whether a deck
        should run or be marked unsupported. An unforwarded feature silently
        reads `false` in this crate, so the suite takes the "unsupported"
        branch and passes vacuously even when the models were compiled in —
        a conformance suite quietly skipping cases is the one outcome it
        must never have.
        """
        manifest = read_text("tools/rspice-conformance/Cargo.toml")
        declared = set(re.findall(r"(?m)^([a-z0-9-]+) = \[", manifest))

        # Only real gates count. A bare `feature = "..."` also occurs in prose
        # inside doc comments, so require it to sit inside a `cfg(...)`.
        gate = re.compile(r'cfg!?\([^)]*feature = "([a-z0-9-]+)"')
        sources = sorted((ROOT / "tools" / "rspice-conformance").rglob("*.rs"))
        self.assertTrue(sources, "the scan read no rspice-conformance source")
        used = set()
        for path in sources:
            used.update(gate.findall(path.read_text(encoding="utf-8", errors="ignore")))

        missing = sorted(used - declared)
        self.assertEqual(
            missing,
            [],
            "rspice-conformance branches on undeclared features (they read false): "
            + ", ".join(missing),
        )

    def test_all_ci_and_release_python_harnesses_are_gated(self) -> None:
        workflow = read_text(".github/workflows/ci.yml")
        for directory in ("tools/ci", "tools/release"):
            for path in (ROOT / directory).glob("test_*.py"):
                self.assertIn(path.relative_to(ROOT).as_posix(), workflow)

    def test_headless_chrome_profiles_survive_a_cleanup_race(self) -> None:
        """Deleting a scratch profile does not get to decide a browser check.

        Chromium's children outlive the process the harness terminates, and a
        late write into the profile makes its removal fail with ENOTEMPTY. That
        failed the Monte Carlo checkpoint on a run whose worker had already
        returned a passing verdict, and took the whole browser job with it.
        """
        scanned, offenders = [], []
        for path in sorted((ROOT / "tools" / "ci").glob("*.py")):
            # Suites name the flag to talk about it; only harnesses pass it.
            if path.name.startswith("test_"):
                continue
            source = path.read_text(encoding="utf-8")
            if "--user-data-dir" not in source:
                continue
            scanned.append(path.name)
            for node in ast.walk(ast.parse(source)):
                if not isinstance(node, ast.Call):
                    continue
                if ast.unparse(node.func) != "tempfile.TemporaryDirectory":
                    continue
                if not any(
                    keyword.arg == "ignore_cleanup_errors"
                    and isinstance(keyword.value, ast.Constant)
                    and keyword.value.value is True
                    for keyword in node.keywords
                ):
                    offenders.append(f"{path.name}:{node.lineno}")

        self.assertLessEqual(
            {
                "browser_workbench.py",
                "check_browser_monte_carlo.py",
                "check_wasm_jit_browser.py",
            },
            set(scanned),
            "a headless-Chrome harness was renamed; this guard no longer reads it",
        )
        self.assertEqual(
            [],
            offenders,
            "a temporary directory handed to Chromium as --user-data-dir must be "
            "built with ignore_cleanup_errors=True",
        )

    def test_veriloga_gated_core_suites_run_on_both_routes(self) -> None:
        """A `veriloga`-gated core suite cannot be added without a lane.

        `cargo test -p rspice-core` resolves the default feature set, under
        which every one of these files compiles to an empty test binary. The
        core lane therefore linked and ran nothing for any of them, and the
        only lane that reached them was nightly's `--workspace` run. Roughly
        nine thousand lines of mixed-signal engine code landed with these
        suites never executed on a pull request, and `connect_module_insertion`
        was already red on `main` when this gate was written.

        The list of files is scanned out of the test directory rather than
        written down here, because a hand-maintained list is the failure being
        fixed: a new gated file would join it only if someone remembered. Each
        route gets the whole set -- the bytecode interpreter and the x64 JIT
        are separate lowerings of the same modules -- minus the explicit
        exclusions above, each of which must still be a gated file, so an
        exclusion for a file that no longer exists fails instead of rotting.
        A step names targets; a target folder brings every file it declares,
        so the files a route runs are exactly the gated set plus the ungated
        files listed for it, and no excluded file rides along in a folder.
        """
        import shlex

        workflow = read_text(".github/workflows/ci.yml")
        files = core_test_files()
        gated = veriloga_gated_core_test_files()

        # A scan that silently collapses to nothing would pass every assertion
        # below, so it must find the suites known to be gated.
        self.assertIn("connect_module_insertion", gated)
        self.assertIn("transient_checkpoint", gated)
        self.assertIn("generated_route_parity", gated)

        for name, reason in VERILOGA_GATED_CORE_TEST_EXCLUSIONS.items():
            self.assertIn(
                name,
                gated,
                f"{name} is excluded but is no longer a Verilog-A-gated file",
            )
            self.assertTrue(reason.strip(), f"{name} needs a written reason")
        gated_expected = gated - set(VERILOGA_GATED_CORE_TEST_EXCLUSIONS)

        for job_name, feature, step_names in VERILOGA_GATED_CORE_TEST_STEPS:
            extras = VERILOGA_ROUTE_UNGATED_CORE_TEST_FILES[feature]
            for name, reason in extras.items():
                with self.subTest(route=feature, extra=name):
                    self.assertIn(
                        name,
                        files,
                        f"{name} is run on {feature} but is no longer a core test file",
                    )
                    self.assertNotIn(
                        name,
                        gated,
                        f"{name} is gated now; list it as a gated target instead",
                    )
                    self.assertTrue(reason.strip(), f"{name} needs a written reason")
            expected = gated_expected | set(extras)
            job = workflow_job_body(workflow, job_name)
            covered: list[str] = []
            for step_name in step_names:
                with self.subTest(step=step_name):
                    step = workflow_step_body(job, step_name)
                    command = shlex.split(step)

                    self.assertEqual(
                        command[:5],
                        ["cargo", "test", "--locked", "-p", "rspice-core"],
                    )
                    features = command[command.index("--features") + 1].split(",")
                    self.assertIn(
                        feature,
                        features,
                        f"{step_name} must select {feature}, got {features}",
                    )
                    # One broken suite must not hide the findings of the
                    # independent ones behind it.
                    self.assertIn("--no-fail-fast", command)
                    covered.extend(
                        command[index + 1]
                        for index, word in enumerate(command)
                        if word == "--test"
                    )

            with self.subTest(route=feature):
                self.assertEqual(
                    len(covered),
                    len(set(covered)),
                    f"{job_name} compiles a target twice: {sorted(covered)}",
                )
                targets = {target for target, _ in files.values()}
                self.assertEqual(
                    set(covered) - targets,
                    set(),
                    f"{job_name} names targets rspice-core does not build",
                )
                run = {name for name, (target, _) in files.items() if target in covered}
                self.assertEqual(
                    run,
                    expected,
                    f"{job_name} does not run every Verilog-A-gated core "
                    f"suite; missing={sorted(expected - run)}, "
                    f"unexpected={sorted(run - expected)}",
                )

    def test_contract_gated_veriloga_suites_have_an_executing_lane(self) -> None:
        """A suite that exists only under a feature needs a step naming it.

        `native-bytecode-contract-tests` reaches constructors production native
        callers cannot use, so these targets link in no default build and no
        `--all-targets` lint reaches them either. `route_parity` -- which holds
        the bytecode and x64 lowerings of one model to each other -- landed with
        no lane at all, which is the same shape of hole as the `veriloga`-gated
        core suites above.
        """
        import shlex

        workflow = read_text(".github/workflows/ci.yml")
        gated = contract_gated_veriloga_test_targets()
        self.assertIn("route_parity", gated, "the contract-gated target scan found nothing")

        named: set[str] = set()
        for line in workflow.splitlines():
            stripped = line.strip()
            if "cargo test" not in stripped or "-p rspice-veriloga" not in stripped:
                continue
            text = stripped.split("run:", 1)[1] if stripped.startswith("run:") else stripped
            try:
                command = shlex.split(text)
            except ValueError:
                continue
            if "--features" not in command:
                continue
            if "native-bytecode-contract-tests" not in command[
                command.index("--features") + 1
            ].split(","):
                continue
            named.update(
                command[index + 1]
                for index, word in enumerate(command)
                if word == "--test"
            )

        self.assertEqual(
            gated - named,
            set(),
            f"contract-gated suites that no step runs: {sorted(gated - named)}",
        )

    def test_model_gated_core_library_units_have_an_executing_build(self) -> None:
        """A core-library unit gated on a generated model runs somewhere.

        The generated-route suites name integration targets, which leave the
        library out, so no job ran these units: VBIC13's static-DAE probe test
        stood red for six weeks unseen, and R2_CMC's task test never
        compiled under its own feature because it leaned on imports only
        DIODE_CMC's tests brought in. Per push, every model the device
        library's units name gets a build carrying that model alone, read from
        the source so a new gate cannot arrive without one.
        """
        model_gate = re.compile(r'feature\s*=\s*"(veriloga-model-[a-z0-9-]+)"')
        device_models = {
            model
            for path in sorted((ROOT / "crates/rspice-core-devices/src").rglob("*.rs"))
            for predicate in cfg_predicates(path.read_text(encoding="utf-8"))
            for model in model_gate.findall(predicate)
        }
        self.assertIn("veriloga-model-vbic13", device_models, "the gate scan found nothing")

        per_push = workflow_step_body(
            workflow_job_body(read_text(".github/workflows/ci.yml"), "generated-veriloga"),
            "Test the device library against each model its units name",
        )
        builds = [
            line.strip()
            for line in per_push.splitlines()
            if line.strip().startswith("cargo test")
        ]
        self.assertEqual(
            builds,
            [
                f"cargo test --locked -p rspice-core-devices --lib --features {model}"
                for model in sorted(device_models)
            ],
            "one build per model, carrying that model alone",
        )

    def test_macos_hardened_jit_uses_only_narrow_execution_entitlements(self) -> None:
        import plistlib

        entitlement_path = ROOT / "crates/rspice-app/macos/RSpice.entitlements"
        with entitlement_path.open("rb") as source:
            entitlements = plistlib.load(source)
        self.assertEqual(
            entitlements,
            {
                "com.apple.security.cs.allow-jit": True,
                "com.apple.security.cs.jit-write-allowlist": True,
            },
        )

    def test_ui_enables_accessibility_backend_for_each_runtime(self) -> None:
        manifest = read_text("crates/rspice-app/Cargo.toml")

        native_dependencies = re.search(
            r'^\[target\.\'cfg\(not\(target_arch = "wasm32"\)\)\'\.dependencies\]'
            r"(.*?)^\[",
            manifest,
            flags=re.DOTALL | re.MULTILINE,
        )
        wasm_dependencies = re.search(
            r'^\[target\.\'cfg\(target_arch = "wasm32"\)\'\.dependencies\]'
            r"(.*?)\Z",
            manifest,
            flags=re.DOTALL | re.MULTILINE,
        )

        self.assertIsNotNone(native_dependencies)
        self.assertIsNotNone(wasm_dependencies)

        native_eframe = re.search(r"^eframe\s*=\s*\{([^}]*)\}", native_dependencies.group(1), re.MULTILINE)
        wasm_eframe = re.search(r"^eframe\s*=\s*\{([^}]*)\}", wasm_dependencies.group(1), re.MULTILINE)
        self.assertIsNotNone(native_eframe)
        self.assertIsNotNone(wasm_eframe)

        native_features = set(re.findall(r'"([^"]+)"', native_eframe.group(1)))
        wasm_features = set(re.findall(r'"([^"]+)"', wasm_eframe.group(1)))
        self.assertIn("accesskit", native_features)
        self.assertNotIn("web_screen_reader", native_features)
        self.assertIn("web_screen_reader", wasm_features)
        self.assertNotIn("accesskit", wasm_features)

        app = read_text("crates/rspice-app/src/workbench/app.rs")
        self.assertIn(
            "options.screen_reader = self.state.settings.browser_spoken_feedback",
            app,
        )

    def test_custom_ui_interactions_have_semantics_and_visible_focus(self) -> None:
        """Painter-backed controls must not bypass egui's accessibility contract."""
        click_pattern = re.compile(
            r"(?<![A-Za-z0-9_])(?:egui::)?Sense::(?:click|click_and_drag)\(\)"
        )
        offenders = []

        for path in sorted(
            path
            for crate in (
                "rspice-app",
                "rspice-app-state",
                "rspice-app-services",
                "rspice-app-runs",
                "rspice-app-workbench",
                "rspice-app-sheets",
                "rspice-app-settings",
                "rspice-app-results",
                "rspice-app-hardcopy",
                "rspice-app-publish",
                "rspice-app-cloud",
                "rspice-app-models",
                "rspice-app-simulate",
                "rspice-app-code",
                "rspice-app-project",
                "rspice-app-design",
            )
            for path in (ROOT / "crates" / crate / "src").rglob("*.rs")
        ):
            source = path.read_text(encoding="utf-8")
            custom_clicks = len(click_pattern.findall(source))
            if custom_clicks == 0:
                continue

            pointer_only_shims = source.count("accessibility-pointer-shim")
            semantic_contracts = source.count(".widget_info(")
            focus_contracts = source.count("paint_focus_ring(") + source.count(
                "paint_focus_ring_outset("
            )
            required = custom_clicks - pointer_only_shims
            if semantic_contracts < required or focus_contracts < required:
                offenders.append(
                    (
                        path.relative_to(ROOT).as_posix(),
                        custom_clicks,
                        pointer_only_shims,
                        semantic_contracts,
                        focus_contracts,
                    )
                )

        self.assertEqual(
            [],
            offenders,
            "every custom click/drag target needs WidgetInfo semantics and a visible "
            "focus ring; pointer-only forwarding shims must be explicitly annotated",
        )

if __name__ == "__main__":
    unittest.main()
