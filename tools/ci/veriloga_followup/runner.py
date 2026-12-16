"""Run tools/ci/veriloga_audit.py --followup from a source checkout."""

from collections import Counter
import csv
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import uuid

from .measurements import measure, require_backend
from .suite import HERE, ROUTES, inventory, signature, subset

ROOT = HERE.parents[2]
MODES = ("inventory", "smoke", "principal", "full", "release")


def output(*cmd):
    return subprocess.check_output(cmd, cwd=ROOT, encoding="utf-8", timeout=60).strip()


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as binary:
        for chunk in iter(lambda: binary.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_json(path, content):
    with path.open("x", encoding="utf-8") as stream:
        json.dump(content, stream, sort_keys=True, allow_nan=False)
        stream.write("\n")


def build(route, mode, target):
    """Select only artifacts returned by this invocation, never a glob or a previous report."""
    if route == "cli":
        package, name = "rspice-cli", "rspice"
        command = ["build", "--bin", name]
    elif route == "wasmi":
        package, name = "rspice-veriloga", "rspice_veriloga"
        command = ["test", "--no-run", "--lib", "--features", "wasm-jit"]
    else:
        package, name = "rspice-core", "veriloga"
        features = "veriloga-native" if route == "native" else "veriloga"
        command = ["test", "--no-run", "--test", name, "--features", features]
    if mode in ("principal", "release"):
        command.append("--release")
    command = ["cargo", *command, "--locked", "-p", package, "--message-format=json-render-diagnostics"]
    env = {**os.environ, "CARGO_TARGET_DIR": str(target)}
    raw = subprocess.check_output(command, cwd=ROOT, env=env, encoding="utf-8", timeout=3600)
    (artifact,) = [
        entry
        for line in raw.splitlines()
        if (entry := json.loads(line))["reason"] == "compiler-artifact"
        and entry["target"]["name"] == name
        and entry["executable"]
    ]
    if mode in ("release", "principal") and artifact["profile"]["opt_level"] == "0":
        raise ValueError(f"{route}: unoptimized release artifact")
    exe = Path(artifact["executable"]).resolve(strict=True)
    return {
        "path": str(exe),
        "sha256": sha256(exe),
        "command": command,
        "target_dir": str(target),
        "features": artifact["features"],
        "profile": artifact["profile"],
        "fresh": artifact["fresh"],
    }


def check_cli_version(version, target, profile, commit):
    expected = f"({target}, {profile} build, commit {commit})"
    if not version.startswith("rspice ") or not version.endswith(expected):
        raise ValueError(f"CLI version {version!r} does not identify this build {expected}")


def validate(cases, report, nonce):
    if report["run"] != nonce:
        raise ValueError("stale follow-up run")
    rows = report["rows"]
    counts = Counter(row["key"] for row in rows)
    if set(counts) != cases.keys() or len(rows) != len(cases):
        raise ValueError(
            f"duplicate {[k for k, n in counts.items() if n != 1]}, missing {sorted(cases.keys() - counts.keys())}, unexpected {sorted(counts.keys() - cases.keys())}"
        )
    errors = []
    for row in rows:
        case = cases[row["key"]]
        try:
            if "error" in row:
                raise ValueError(row["error"])
            required = {"key", "backend", "values"}
            if case.route == "wasmi":
                required.add("postfix")
            if row.keys() != required:
                raise ValueError(f"missing or unexpected result fields {required ^ row.keys()}")
            require_backend(case, row["backend"])
            case.check(row["values"])
            if case.route == "wasmi":
                case.check(row["postfix"])
        except (ValueError, TypeError) as exc:
            errors.append(f"{case.key}: {exc}")
    if errors:
        raise ValueError(f"{len(errors)} nonpassing observations\n" + "\n".join(errors))


def self_tests(cases):
    """Failures must be caught even if a producer returns status zero."""
    a, b, w = [
        cases[key]
        for key in (
            "calculus/native/exponent.parameter",
            "dynamic/native/dyn.ddt.addidt0",
            "wasm/wasmi/tanh",
        )
    ]
    test = {c.key: c for c in (a, b, w)}
    native, dynamic = [dict(key=c.key, backend="NativeJit", values=list(c.expected)) for c in (a, b)]
    wasm = dict(key=w.key, backend="wasmi", values=list(w.expected), postfix=list(w.expected))
    good = [native, dynamic, wasm]
    validate(test, {"run": "fresh", "rows": good}, "fresh")
    bad = [
        ("drop", good[1:]),
        ("duplicate", good + [native]),
        ("stale", good),
        ("fallback", [dict(native, backend="Interpreter"), dynamic, wasm]),
        ("skip", [dict(native, skipped=True), dynamic, wasm]),
        ("wrong value", [dict(native, values=[1.0, *a.expected[1:]]), dynamic, wasm]),
        ("missing AC", [dict(native, values=native["values"][:-1]), dynamic, wasm]),
        ("wrong imaginary", [native, dict(dynamic, values=[*b.expected[:2], 123]), wasm]),
        ("nan", [native, dynamic, dict(wasm, values=[0, 0, math.nan])]),
        ("wrong postfix", [native, dynamic, dict(wasm, postfix=[0, 0, 0])]),
        ("bad Wasm status", [native, dynamic, dict(wasm, values=[1, *w.expected[1:]])]),
    ]
    for profile, commit in [("debug", "current"), ("release", "old")]:
        try:
            check_cli_version(
                f"rspice 0.1 (host, {profile} build, commit {commit})", "host", "release", "current"
            )
        except ValueError:
            continue
        raise AssertionError("accepted CLI with the wrong profile or commit")
    for name, rows in bad:
        try:
            validate(test, {"run": "old" if name == "stale" else "fresh", "rows": rows}, "fresh")
        except ValueError:
            continue
        raise AssertionError(f"negative follow-up self-test accepted {name}")


def prior_reports(directory, cases, observed):
    """Keep --dec16 compatible. The richer follow-up check already verified both AC components."""
    reports = []
    for route in ("cli", "vm", "native"):
        rows = []
        for key, case in cases.items():
            if case.suite != "prior" or case.route != route:
                continue
            values = observed[key]["values"]
            if route == "cli":
                if case.request["kind"] == "ac":
                    values = values[::2]
                rows.append(
                    {"case": case.name, "status": "PASS", "observed": ",".join(map(str, values))}
                )
            else:
                name, gate = case.name.split("/gate=")
                rows.append(
                    {"case": name, "gate": gate, "status": "PASS", "measured_V": str(values[0])}
                )
        with (directory / f"dec16-{route}.tsv").open("x", encoding="utf-8", newline="") as f:
            writer = csv.DictWriter(f, fieldnames=rows[0], delimiter="\t")
            writer.writeheader()
            writer.writerows(rows)
        reports.append(rows)
    return reports


def run(mode, destination, cli, check_dec16):
    catalog = inventory()
    self_tests(catalog)
    print("Verified 1,241 follow-up keys, analytical references and negative self-tests.", flush=True)
    if mode == "inventory":
        return
    cases = subset(catalog, mode)
    root = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    run_id = uuid.uuid4().hex
    directory = (destination or root / "followup-results" / run_id).resolve()
    directory.mkdir(parents=True, exist_ok=False)
    print(f"Fresh evidence in {directory}", flush=True)
    metadata = {
        "mode": mode,
        "run": run_id,
        "contract": signature(catalog),
        "commit": output("git", "rev-parse", "HEAD"),
        "changes": output("git", "status", "--porcelain"),
        "rustc": output("rustc", "-vV"),
        "cargo": output("cargo", "-Vv"),
        "target": os.environ.get("CARGO_BUILD_TARGET")
        or output("rustc", "-vV").split("host: ")[1].splitlines()[0],
        "cache": "Fresh per-route RSPICE_VERILOGA_CACHE_DIR reused only for the warm replay",
        "workers": {},
    }
    if mode == "release" and metadata["changes"]:
        raise ValueError("release evidence requires a clean checkout")
    write_json(directory / "reference-keys.json", [c.describe() for c in cases.values()])
    previous = None
    for round_name in ("cold", "warm") if mode in ("full", "release") else ("cold",):
        workers = {}
        for route in ROUTES:
            if not any(case.route == route for case in cases.values()):
                continue
            if route == "cli" and cli:
                path = cli.resolve(strict=True)
                workers[route] = {
                    "path": str(path),
                    "sha256": sha256(path),
                    "build": "supplied release CLI",
                }
            else:
                # The smoke job reuses the existing single native CI lane.
                target = root if mode == "smoke" else root / "followup-build" / route
                workers[route] = build(route, mode, target)
            if route == "cli":
                version = output(workers[route]["path"], "--version")
                profile = "release" if mode in ("principal", "release") else "debug"
                check_cli_version(version, metadata["target"], profile, metadata["commit"])
                workers[route]["version"] = version
        metadata["workers"][round_name] = workers
        write_json(directory / f"{round_name}-workers.json", metadata)
        nonce = run_id + "-" + round_name
        report = {"run": nonce, "rows": measure(cases, workers, directory, round_name, nonce)}
        write_json(directory / f"{round_name}-samples.json", report)
        validate(cases, report, nonce)
        observed = {row["key"]: row for row in report["rows"]}
        if previous is not None:
            for route, worker in workers.items():
                if worker["sha256"] != metadata["workers"]["cold"][route]["sha256"]:
                    raise ValueError(f"worker {route} changed during the warm run")
            for key, row in observed.items():
                if row != previous[key]:
                    raise ValueError(f"{key}: answers changed across cache states")
        previous = observed
        print(f"{round_name}: {len(cases)} observations passed.", flush=True)
    if output("git", "rev-parse", "HEAD") != metadata["commit"]:
        raise ValueError("the checkout changed during the run")
    if mode in ("full", "release"):
        check_dec16(*prior_reports(directory, cases, observed))
