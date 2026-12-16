"""Drive the actual CLI and test binaries, never a cached result or an expected column."""

import csv
import json
import math
import os
from pathlib import Path
import re
import subprocess

from .suite import Case


def require_backend(case: Case, reported: str):
    if case.route == "wasmi":
        if reported != "wasmi":
            raise ValueError(f"{case.key}: expected Wasmi, got {reported!r}")
        return
    if case.route != "cli" and case.suite != "coupled":
        expected = {"vm": "Interpreter", "native": "NativeJit"}[case.route]
        if reported != expected:
            raise ValueError(f"{case.key}: expected {expected}, got {reported!r}")
        return

    expected = "interpreter" if case.route == "vm" else "native JIT"
    fields = {}
    for entry in reported.split("; "):
        name, value = entry.split(": ", 1)
        if name in fields:
            raise ValueError(f"{case.key}: duplicate backend {name}")
        fields[name] = value
    if (
        fields.get("analog") != expected
        or "fallback" in reported.lower()
        or fields.get("small-signal", expected) != expected
        or (case.request["kind"] in ("ac", "noise") and "small-signal" not in fields)
    ):
        raise ValueError(f"{case.key}: expected {expected}, got {reported!r}")


def cli_values(case, source):
    table = csv.DictReader(line for line in source if not line.startswith("#"))
    header = table.fieldnames
    if not header or len(set(header)) != len(header):
        raise ValueError("missing or duplicate CSV headings")
    rows = list(table)
    if not rows or any(None in row or None in row.values() for row in rows):
        raise ValueError("missing or malformed samples")
    query = case.request
    signal = query["signal"]
    kind = query["kind"]
    if kind == "op":
        sign = -1 if query.get("invert") else 1
        return [sign * float(r["value"]) for r in rows if r["signal"] == signal]
    if kind == "tran":
        times = [float(r["time"]) * 1e9 for r in rows]
        if not all(math.isfinite(t) for t in times) or any(x > y for x, y in zip(times, times[1:])):
            raise ValueError("invalid transient time axis")
        selected = []
        for t in query["times"]:
            index = min(range(len(times)), key=lambda i: abs(times[i] - t))
            # Earlier relay and clock fixtures use 100 ps output steps.
            # Pulse tests must land at the requested edge itself.
            if abs(times[index] - t) >= (0.051 if case.suite == "prior" else 1e-9):
                raise ValueError(f"missing transient sample at {t} ns")
            selected.append(float(rows[index][signal]))
        if abs(times[-1] - 6.0) >= 1e-9:
            raise ValueError("truncated transient")
        return selected
    if kind == "dc":
        axis = header[0]
        start = float(query["analysis"].split()[2])
        if [float(r[axis]) for r in rows] != [start, start + 1]:
            raise ValueError("wrong sweep values")
        return [float(r[signal]) for r in rows]
    if [float(r["frequency"]) for r in rows] != [1.0, 10.0]:
        raise ValueError("expected exactly 1 Hz and 10 Hz")
    columns = ["onoise_spectrum"] if kind == "noise" else [f"Re({signal})", f"Im({signal})"]
    return [float(r[key]) for r in rows for key in columns]


def run_cli(case, exe, directory, round_name, env):
    p = case.request
    if round_name == "cold":
        directory.mkdir()
        (directory / "dut.vams").write_text(p["source"], encoding="utf-8")
        deck = (
            f'* {case.key}\n.va "dut.vams" module=dut\nX1 {p["nodes"]} dut\n'
            f"{p['setup']}\n{p['analysis']}\n.end\n"
        )
        (directory / "test.cir").write_text(deck, encoding="utf-8")
    output = directory / f"{round_name}.csv"
    if output.exists():
        raise ValueError("stale CLI samples")
    result = subprocess.run(
        [exe, "run", "test.cir", "--no-store", "-f", "csv", "-o", output.name],
        cwd=directory,
        env=env,
        capture_output=True,
        encoding="utf-8",
        errors="replace",
        timeout=60,
    )
    log = result.stdout + result.stderr
    if result.returncode or not output.is_file():
        raise ValueError(f"CLI status {result.returncode}, no usable output: {log[-800:]}")
    banners = re.findall(r"^Backends: (.+)$", log, re.MULTILINE)
    if len(banners) != 1 or re.search(r"\bfallback\b", log, re.I):
        raise ValueError(f"no unambiguous backend evidence: {log[-800:]}")
    with output.open(encoding="utf-8-sig", newline="") as source:
        return {"key": case.key, "backend": banners[0], "values": cli_values(case, source)}


def run_probes(cases, exe, directory, nonce, env):
    directory.mkdir()
    requests = [{"key": case.key, **case.request} for case in cases]
    (directory / "requests.json").write_text(
        json.dumps({"run": nonce, "requests": requests}), encoding="utf-8"
    )
    test = (
        "wasm_jit::tests::followup_numerical_probes"
        if cases[0].route == "wasmi"
        else "followup::numerical_probes"
    )
    subprocess.run(
        [exe, "--exact", test, "--test-threads=1"],
        check=True,
        timeout=360,
        env={**env, "RSPICE_FOLLOWUP_PROBES": str(directory)},
    )
    output = json.loads((directory / "samples.json").read_text(encoding="utf-8"))
    if output["run"] != nonce:
        raise ValueError("stale probe output")
    return output["rows"]


def measure(cases, workers, root, round_name, nonce):
    observed = []
    for route, worker in workers.items():
        group = [case for case in cases.values() if case.route == route]
        if not group:
            continue
        directory = root / route
        if round_name == "cold":
            directory.mkdir()
        env = {**os.environ, "RSPICE_VERILOGA_CACHE_DIR": str(directory / "cache")}
        exe = Path(worker["path"])
        if route != "cli":
            observed.extend(run_probes(group, exe, directory / round_name, nonce, env))
            continue
        for i, case in enumerate(group):
            try:
                observed.append(run_cli(case, exe, directory / str(i), round_name, env))
            except (ValueError, KeyError, subprocess.TimeoutExpired) as exc:
                observed.append({"key": case.key, "error": str(exc)})
    return observed
