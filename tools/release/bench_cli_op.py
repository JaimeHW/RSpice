"""Compare two rspice builds on stable and conditional OP sweeps.

    python tools/release/bench_cli_op.py path/to/baseline path/to/candidate
    python tools/release/bench_cli_op.py --stress path/to/rspice
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile

from cli_release.benchmark import measure, summarize, trials


def deck(conditional, points, variants=1):
    extra = f".if (p > {points // 2})\nR2 out 0 {{p}}\n.endif\n" if conditional else ""
    source = "1" if variants == 1 else "{level}\n.param level=1"
    alters = "".join(f".alter V{i}\n.param level={i}\n" for i in range(2, variants + 1))
    return (f"* OP reference sweep\nV1 out 0 {source}\nR1 out 0 {{p}}\n.param p=1\n"
            + extra + f".step param p 1 {points} 1\n.op\n.meas op load max I(V1)\n"
            + alters + ".end\n")


def check_results(path, conditional, points, variants=1, run_id=None):
    result = json.loads(path.read_bytes())
    if run_id is not None and result["run_id"] != run_id:
        raise ValueError("measurement and summary run IDs differ")
    rows = result["measurements"]
    total = points * variants
    if (result["accepted"] is not True or len(rows) != total or
            len({row["run"] for row in rows}) != total):
        raise ValueError(f"expected {total} distinct accepted OP results")
    for i, row in enumerate(rows):
        variant, index = divmod(i, points)
        p = index + 1
        expected = (-2.0 if conditional and p > points // 2 else -1.0) * (variant + 1) / p
        if (row["name"] != "LOAD" or not row["passed"] or
                not math.isclose(row["value"], expected, rel_tol=1e-12)):
            raise ValueError(f"incorrect current at p={p}, expected {expected}, got {row}")
    return hashlib.sha256(json.dumps(rows, sort_keys=True).encode()).hexdigest()


def compare(binaries, conditional, points, repeats):
    observations = {label: [] for label in binaries}
    reference = None
    with tempfile.TemporaryDirectory(prefix="rspice-op-") as scratch:
        root = Path(scratch)
        for index, label in trials(repeats):
            # New output directory per invocation prevents stale artifact success.
            work = root / f"{label}-{index}"
            work.mkdir()
            (work / "sweep.cir").write_text(deck(conditional, points), encoding="ascii")
            (work / "config.toml").write_text("", encoding="ascii")
            cmd = [binaries[label], "--config", "config.toml", "--quiet", "run",
                   "sweep.cir", "--timings", "times.json", "--meas-file", "measurements.json"]
            sample = measure(cmd, work, work / "stdout", work / "stderr")
            if sample["returncode"]:
                raise RuntimeError((work / "stderr").read_text(errors="replace"))
            identity = check_results(work / "measurements.json", conditional, points)
            if reference is not None and identity != reference:
                raise ValueError(f"{label} trial {index} changed result identities or values")
            reference = identity
            timing = json.loads((work / "times.json").read_bytes())
            op = timing["operating_point"]
            if op["solves"] != points:
                raise ValueError(f"expected {points} OP solves, got {op}")
            if index:
                sample.update({key: timing[key] for key in
                               ["total_wall_s", "preflight_s", "build_s", "circuit_builds"]})
                sample.update(solves=op["solves"], op_s=op["wall_s"])
                observations[label].append(sample)
    stats = {"answers_sha256": reference}
    for label, samples in observations.items():
        stats[label] = summarize(samples)
        for key in ["total_wall_s", "preflight_s", "build_s", "circuit_builds", "op_s"]:
            stats[label]["median_" + key] = statistics.median(row[key] for row in samples)
    return stats


def stress(binary, repeats):
    # Axis points are serial. Four .ALTER variants provide independent work
    # with distinct currents so a completion-order mix-up is observable.
    points, variants = 128, 4
    workers = [1] + [2, 4] * repeats
    reference = None
    with tempfile.TemporaryDirectory(prefix="rspice-stress-") as scratch:
        for trial, jobs in enumerate(workers):
            work = Path(scratch) / str(trial)
            work.mkdir()
            (work / "sweep.cir").write_text(deck(True, points, variants), encoding="ascii")
            command = [binary, "--isolated", "--shipped-limits", "--quiet", "run", "sweep.cir",
                       "-j", str(jobs), "--no-store", "--summary", "-",
                       "--meas-file", "measurements.json"]
            result = json.loads(subprocess.check_output(command, cwd=work, timeout=180))
            if (result["execution"]["workers"] != jobs or
                    result["execution"]["parallel"] is not (jobs > 1) or
                    result["accepted"] is not True or result["raw_passed"] is not True or
                    result["counts"]["runs"] != points * variants or not result["run_id"]):
                raise ValueError(f"unexpected sweep verdict or schedule in trial {trial}")
            digest = check_results(work / "measurements.json", True, points, variants, result["run_id"])
            if reference is not None and digest != reference:
                raise ValueError(f"trial {trial} changed result identities or measurements")
            reference = digest
    return {"tool": result["tool"], "workers": workers, "points_per_variant": points,
            "variants": variants, "answers_sha256": reference}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path, help="baseline executable, or the binary to stress")
    parser.add_argument("candidate", type=Path, nargs="?")
    parser.add_argument("--stress", action="store_true", help="verify repeated 512-point sweeps")
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
    if args.repeats < 5:
        parser.error("at least five repeats are required")
    if args.stress:
        if args.candidate is not None:
            parser.error("--stress accepts exactly one executable")
        print(json.dumps(stress(args.baseline.resolve(strict=True), args.repeats), indent=2))
        return
    if args.candidate is None:
        parser.error("supply a candidate executable or use --stress")
    binaries = {"baseline": args.baseline.resolve(strict=True),
                "candidate": args.candidate.resolve(strict=True)}
    results = {
        "binaries": {label: hashlib.sha256(path.read_bytes()).hexdigest()
                     for label, path in binaries.items()},
        "sweeps": {
            points: {name: compare(binaries, conditional, points, args.repeats)
                     for name, conditional in [("stable", False), ("conditional", True)]}
            for points in (16, 128, 320)
        },
    }
    print(json.dumps(results, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
