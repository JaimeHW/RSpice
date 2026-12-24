#!/usr/bin/env python3
"""Inventory profile references and prevent reintroducing retired dialect reads.

Run without arguments for the CI check. --inventory lists candidate sites as
TSV for review, including definitions, derived flags and in-tree code generators.
The categories describe review areas. They do not certify an individual use.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[2]
PROFILE = re.compile(
    r"\b(?:SpiceDialect|SpiceInputProfile|ExpressionDialect|SourceSimulator|"
    r"source_simulator|parse_dialect|expression_dialect|spice_dialect|"
    r"input_profile|rspice_(?:source|exp_repeat|statistics|dialect)|"
    r"(?:xyce|ngspice)_(?:dialect|compatibility)|read_suffixes_as_ngspice|"
    r"ltspice_operators|SourceRules|FunctionProbeOperands)\b", re.IGNORECASE,
)
ENGINE = "crates/rspice-core/src/engine/"
# These components now consume resolved controls. Source waveform and
# initial-condition interpretation remain outside this list.
INDEPENDENT = {
    ENGINE + "transient/" + name + ".rs"
    for name in (
        "step_proposal", "step_control", "truncation", "quiet_step", "rescue",
        "residual", "companion_stamps", "network_load", "state_commit",
    )
} | {
    "crates/rspice-cli/src/commands/run/xyce_files.rs",
    "crates/rspice-cli/src/commands/run/advanced.rs",
    "crates/rspice-core/src/analysis/measure/stream.rs",
    "crates/rspice-core/src/circuit/scheduler.rs",
    "crates/rspice-simulation/src/engine_bridge/transient.rs",
    "crates/rspice-simulation/src/engine_services/sweeps/parametric.rs",
    ENGINE + "control/transient.rs",
    ENGINE + "small_signal_state.rs",
    ENGINE + "noise.rs",
    ENGINE + "noise/port.rs",
    ENGINE + "hb/pnoise/bjt.rs",
    ENGINE + "pss_event/pnoise.rs",
    ENGINE + "pss_noise.rs",
    ENGINE + "transient/device_noise.rs",
    "crates/rspice-core-devices/src/device/mosfet/classic/operating_point.rs",
    ENGINE + "hb/state.rs",
    ENGINE + "pss/variational.rs",
    ENGINE + "convergence/solve.rs",
    ENGINE + "convergence/damping.rs",
    ENGINE + "convergence/residuals.rs",
    ENGINE + "convergence/tolerances.rs",
    ENGINE + "convergence/continuation.rs",
}
RETIRED = (
    (re.compile(r"\.\s*verilog_a_physical_constants\s*\("), "use the shared Verilog-A k/q"),
    (re.compile(r"\b(?:spice_dialect|dialect)\s*\.\s*physical_constants\s*\("),
     "choose constants by equation"),
    (re.compile(r"\b(?:pnoise_physical_constants|configure_noise_physical_constants)\s*\("),
     "use the source's own noise constants"),
    (re.compile(r'\.contains\s*\(\s*"RSPICE_STATISTICS=SAMPLE"'), "read the resolved sampling mode"),
)


def area(path: str) -> str:
    if "netlist/" in path or "spice_number" in path or "/expr/" in path:
        return "interpretation"
    if "receipt" in path or "checkpoint" in path or "replay" in path:
        return "provenance"
    if "builder" in path or "model-library" in path:
        return "model binding"
    if "measure" in path or "projection" in path or "output" in path or "export" in path:
        return "measurement/output"
    if "config" in path or "options" in path or "contract" in path:
        return "configuration"
    if "core-devices" in path or "/analysis/" in path or path.startswith(ENGINE):
        return "calculation review"
    return "entry point/API"


def production_lines(source: str):
    # Hide top-level inline test modules, keeping the original line numbers.
    # Vendored Rust and test fixtures are excluded by the path filter.
    testing = False
    pending = False
    for number, line in enumerate(source.splitlines(), 1):
        if testing:
            if line == "}":
                testing = False
            continue
        if line.startswith("#[cfg(test)]"):
            pending = True
            continue
        if pending and line.startswith("use ") and line.endswith(";"):
            pending = False
            continue
        if pending and re.match(r"(?:pub\S* )?mod \w+ \{", line):
            testing = True
            pending = False
            continue
        if line and not line.startswith("#"):
            pending = False
        if not line.lstrip().startswith("//"):
            yield number, line


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inventory", action="store_true")
    args = parser.parse_args()
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "crates/*/src/*.rs", "crates/*/build.rs", "tools/*/src/*.rs"],
        cwd=ROOT,
    ).decode("utf-8").split("\0")
    checked = set()
    failures = []
    if args.inventory:
        print("review area\tpath\tline\treference")
    for path in paths:
        if not path or "/tests/" in path or Path(path).stem.endswith(("tests", "_test")):
            continue
        checked.add(path)
        raw = (ROOT / path).read_bytes()
        lower = raw.lower()
        inventory = args.inventory or path in INDEPENDENT
        has_rule = b"physical_constants" in lower or b"rspice_statistics" in lower
        if not has_rule and not inventory:
            continue
        if not has_rule and not any(word in lower for word in (
            b"dialect", b"profile", b"simulator", b"rspice_", b"compatibility",
            b"functionprobeoperands", b"ltspice_operators", b"sourcerules", b"suffixes_as_",
        )):
            continue
        lines = list(production_lines(raw.decode("utf-8")))
        for number, line in lines:
            if inventory and PROFILE.search(line):
                if args.inventory:
                    print(area(path), path, number, line.strip(), sep="\t")
                if path in INDEPENDENT:
                    failures.append(f"{path}:{number} reads source syntax in a resolved consumer")
        if not has_rule:
            continue
        code = "\n".join(line for _, line in lines)
        for rule, remedy in RETIRED:
            match = rule.search(code)
            if match:
                number = lines[code.count("\n", 0, match.start())][0]
                failures.append(f"{path}:{number} {remedy}")
    for path in sorted(INDEPENDENT - checked):
        failures.append(f"check the renamed or missing boundary file {path}")
    for failure in failures:
        print(failure)
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
