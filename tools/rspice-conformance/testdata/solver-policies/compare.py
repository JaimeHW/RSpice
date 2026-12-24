# /// script
# requires-python = ">=3.10"
# dependencies = ["psutil>=6,<8"]
# ///
"""Compare algorithm policies against unchanged Xyce conformance contracts."""

import argparse
import csv
import hashlib
import json
import os
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
import subprocess
import tempfile
import time

import psutil


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
CORPUS = ROOT / "tests" / "xyce"
POLICIES = ("reference", "native-matrix", "native-nonlinear", "native-timestep",
            "native-periodic", "native")


def classify(case, fields):
    if fields.get("relative_path") != case["deck"] or fields.get("contract") != case["contract"]:
        return "contract"
    if fields.get("expected_unsupported") != "false" or fields.get("upstream_excluded") != "false":
        return "skipped"
    error = fields["error"].lower()
    if fields["passed"] == "true" and not error and fields["mismatch_count"] == "0":
        return "pass"
    if any(word in error for word in ("timeout", "timed out", "deadline", "time limit")):
        return "timeout"
    if fields["mismatch_count"] != "0":
        return "mismatch"
    return "error"


def run_case(runner, case, policy):
    limit_ms = int(case["limit_ms"])
    with tempfile.TemporaryDirectory() as temp:
        output = Path(temp) / "result.txt"
        command = [
            runner, "--test-dir", CORPUS, "--circuit", CORPUS / case["deck"],
            "--max-time-per-test-ms", str(limit_ms), "--result", output,
            "--numerical-policy", policy,
        ]
        log = Path(temp) / "child.log"
        env = {**os.environ, "RSPICE_MODELS_DIR": str(ROOT / "models")}
        started = time.monotonic()
        peak = 0
        timeout = False
        with log.open("wb") as stderr, psutil.Popen(
            command, cwd=HERE.parents[1], env=env, stdout=stderr, stderr=stderr
        ) as child:
            while child.poll() is None:
                try:
                    info = child.memory_info()
                    peak = max(peak, getattr(info, "peak_wset", info.rss))
                except psutil.NoSuchProcess:
                    break
                if time.monotonic() - started > limit_ms / 1000 + 1:
                    child.kill()
                    timeout = True
                    break
                time.sleep(0.025)
            child.wait()
        elapsed = round((time.monotonic() - started) * 1000)
        fields = {}
        if output.is_file():
            for line in output.read_text(encoding="utf8").splitlines():
                key, _, value = line.partition("=")
                fields[key] = value
        if timeout:
            status = "timeout"
        elif child.returncode or not fields:
            status = "runner"
        else:
            status = classify(case, fields)
        return {
            "deck": case["deck"], "policy": policy, "status": status, "limit_ms": limit_ms,
            "wall_ms": elapsed, "peak_sample_bytes": peak, "result": fields,
            "exit": child.returncode, "log": log.read_text(encoding="utf8", errors="replace"),
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runner", type=Path, help="release rspice-xyce-case-runner executable")
    parser.add_argument("output", type=Path, help="new directory for raw results and summary")
    parser.add_argument("--jobs", type=int, default=1)
    args = parser.parse_args()
    runner = args.runner.resolve(strict=True)
    for var in ("RSPICE_SOLVER", "RSPICE_PIVREL", "RSPICE_PIVTOL"):
        if var in os.environ:
            parser.error(f"unset {var} before comparing matrix settings")
    with (HERE / "xyce.tsv").open(encoding="utf8") as manifest:
        cases = list(csv.DictReader(manifest, delimiter="\t"))
    for case in cases:
        if not (CORPUS / case["deck"]).is_file():
            parser.error(f"missing deck {case['deck']}")
    args.output.mkdir(parents=True)
    (args.output / "runner.sha256").write_text(
        hashlib.sha256(runner.read_bytes()).hexdigest() + "\n", encoding="ascii"
    )
    summaries = {case["deck"]: {} for case in cases}
    alignments = {deck: {} for deck in summaries}
    with (args.output / "results.jsonl").open("w", encoding="utf8") as raw:
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            futures = [
                pool.submit(run_case, runner, case, policy)
                for policy in POLICIES for case in cases
            ]
            for future in as_completed(futures):
                row = future.result()
                print(json.dumps(row), file=raw, flush=True)
                summaries[row["deck"]][row["policy"]] = row["status"]
                alignments[row["deck"]][row["policy"]] = row["result"].get("transient_grid_alignment")
                print(row["policy"], row["deck"], row["status"], flush=True)
    with (args.output / "outcomes.tsv").open("w", newline="", encoding="utf8") as output:
        writer = csv.DictWriter(output, ["deck", *POLICIES], delimiter="\t", lineterminator="\n")
        writer.writeheader()
        for deck, statuses in summaries.items():
            for policy, status in statuses.items():
                if status == "pass" and alignments[deck][policy] != alignments[deck]["reference"]:
                    statuses[policy] = "alignment-change"
            writer.writerow({"deck": deck, **statuses})
    # Candidate differences are observations. Failure of the reference run
    # or a change of contract makes the trial inconclusive.
    bad = {"runner", "contract", "skipped"}
    if any(s["reference"] != "pass" or bad.intersection(s.values()) for s in summaries.values()):
        raise SystemExit("A reference, contract or runner failed. Inspect results.jsonl.")


if __name__ == "__main__":
    main()
