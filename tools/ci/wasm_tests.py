"""Build each WebAssembly test image once, reconcile discovery and verify browser/Node results."""

import argparse
from collections import Counter
import json
from pathlib import Path
import re
import subprocess
import time

CORE = ("netlist", "analyses", "xspice", "transient", "engine", "periodic", "devices",
        "small_signal", "wasm_engine_numerics", "wasm_expression_kernels")
SMOKE = {
    "netlist": "forward_parameters::forward_root_aliases_preserve_complex_values_and_drive_the_circuit",
    "analyses": "control_dc::nested_dc_run_matches_direct_and_independent_resistor_equations",
}
# Non-core targets have a mix of imported macros and inline test modules. Require
# an independent anchor in each, plus a result for every name the runner lists.
OTHER = {
    "rspice-cloud-client": ("rspice-cloud-client", "wasm_transport::tests::javascript_timer_conversion_is_nonzero_and_saturating"),
    "browser_clock": ("rspice-app-state", "wall_clock_adjustments_do_not_change_elapsed_time"),
    "browser_store": ("rspice-app-state", "records_written_read_back_list_and_delete"),
    "browser_projects": ("rspice-app-services", "a_version_takes_the_place_of_a_kept_project_and_goes_back"),
    "browser_worker_transport": ("rspice-worker", "nested_dc_curves_and_exact_traversal_survive_the_worker_and_structured_clone"),
    "browser_results_store": ("rspice-worker", "a_segment_written_from_its_rows_reads_back_every_sample"),
    "shipped_source_jit": ("rspice-worker", "every_shipped_source_reaches_its_pinned_browser_jit_outcome"),
}
# Opt-in storage stress case, intentionally excluded from routine OPFS tests.
IGNORED = {"browser_results_store": {"a_one_gibibyte_segment_reads_back_every_sample"}}


def build(target):
    package = "rspice-core" if target in CORE else OTHER[target][0]
    name = package.replace("-", "_") if package == target else target
    command = ["cargo", "test", "--locked", "--no-run", "--message-format=json-render-diagnostics",
               "-p", package, "--target", "wasm32-unknown-unknown"]
    command += ["--lib"] if package == target else ["--test", target]
    if target in CORE:
        command += ["--release", "--no-default-features", "--features", "veriloga-wasm-jit"]
    elif target == "shipped_source_jit":
        command.append("--release")
    print("+", *command, flush=True)
    messages = subprocess.check_output(command, text=True)
    images = [row["executable"] for row in map(json.loads, messages.splitlines())
              if row["reason"] == "compiler-artifact" and row["target"]["name"] == name
              and row["profile"]["test"] and row["executable"]]
    if len(images) != 1 or not images[0].endswith(".wasm"):
        raise ValueError(f"{target}: expected one Cargo test image, got {images}")
    return images[0]


def core_annotations(target):
    # These modules use one wasm_bindgen_test attribute per function. Reconcile
    # against --list so macros, cfg and newly unlinked modules cannot silently
    # change coverage. Model any intentional differences here by name.
    root = Path(__file__).resolve().parents[2] / "crates/rspice-core/tests" / target
    files = root.rglob("*.rs") if root.is_dir() else [root.with_suffix(".rs")]
    tests = []
    for path in files:
        source = path.read_text(encoding="utf-8")
        modules = path.relative_to(root).with_suffix("").parts if path != root.with_suffix(".rs") else ()
        for name in re.findall(r"^ *#\[.*wasm_bindgen_test.*\]\s*(?:#\[.*\]\s*)*fn (\w+)\(", source, re.M):
            tests.append("::".join((*modules, name)))
    return tests


def select(target, listing, smoke):
    names = re.findall(r"^(\S+): test$", listing, re.M)
    discovered = set(names)
    if not discovered or len(discovered) != len(names):
        raise ValueError(f"{target}: empty or duplicate discovery")
    if target in CORE:
        expected = Counter(core_annotations(target))
        actual = Counter(names)
        if expected != actual:
            raise ValueError(f"{target}: missing {expected - actual}, unexpected {actual - expected}")
    elif OTHER[target][1] not in discovered:
        raise ValueError(f"{target}: required test missing")
    if smoke:
        if SMOKE.get(target) not in discovered:
            raise ValueError(f"{target}: required smoke test missing")
        return {SMOKE[target]}
    return discovered


def verify(selected, output, ignored):
    passed = re.findall(r"^test (\S+) \.\.\. ok$", output, re.M)
    skipped = re.findall(r"^test (\S+) \.\.\. ignored(?:, .*)?$", output, re.M)
    totals = re.findall(r"^test result: ok\. (\d+) passed; 0 failed; (\d+) ignored;", output, re.M)
    if (not passed or Counter(passed) != Counter(selected - ignored)
            or Counter(skipped) != Counter(ignored) or not ignored <= selected
            or totals != [(str(len(passed)), str(len(skipped)))]):
        raise ValueError(f"incomplete test results: missing {selected - set(passed + skipped)}, "
                         f"unexpected {set(passed + skipped) - selected}, ignored {skipped}, totals {totals}")


def run(target, smoke):
    runner = ["wasm-bindgen-test-runner", build(target)]
    listing = subprocess.check_output([*runner, "--list"], text=True)
    selected = select(target, listing, smoke)
    if smoke:
        runner.extend(["--exact", SMOKE[target]])
    print("+", *runner, flush=True)
    with subprocess.Popen(runner, stdout=subprocess.PIPE, text=True) as process:
        lines = []
        for line in process.stdout:
            print(line, end="", flush=True)
            lines.append(line)
        if process.wait():
            raise subprocess.CalledProcessError(process.returncode, runner)
    verify(selected, "".join(lines), IGNORED.get(target, set()))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("targets", nargs="+", choices=[*CORE, *OTHER])
    args = parser.parse_args()
    failed = []
    for target in args.targets:
        start = time.monotonic()
        try:
            run(target, args.smoke)
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            print(f"{target}: {error}", flush=True)
            failed.append(target)
        finally:
            print(f"{target} build and test: {time.monotonic() - start:.1f}s", flush=True)
    if failed:
        raise SystemExit(f"WebAssembly test failures: {', '.join(failed)}")
