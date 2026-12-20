"""Compare two rspice builds on stable and conditional OP sweeps.

    python tools/release/bench_cli_op.py path/to/baseline path/to/candidate
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
from pathlib import Path
import statistics
import tempfile

from cli_release.benchmark import measure, summarize, trials


def deck(conditional, points):
    extra = f".if (p > {points // 2})\nR2 out 0 {{p}}\n.endif\n" if conditional else ""
    return ("* OP reference sweep\nV1 out 0 1\nR1 out 0 {p}\n.param p=1\n"
            + extra + f".step param p 1 {points} 1\n.op\n.meas op load max I(V1)\n.end\n")


def check_results(path, conditional, points):
    result = json.loads(path.read_bytes())
    rows = result["measurements"]
    if (not result["accepted"] or len(rows) != points or
            len({row["run"] for row in rows}) != points):
        raise ValueError(f"expected {points} distinct accepted OP results")
    for p, row in enumerate(rows, 1):
        expected = (-2.0 if conditional and p > points // 2 else -1.0) / p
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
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
