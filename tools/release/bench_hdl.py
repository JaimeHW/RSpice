"""Measure CLI132 on two same-profile executables. Writes one JSON result.

    python tools/release/bench_hdl.py BASELINE CANDIDATE --output trial.json
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import platform
import tempfile

from cli_release.benchmark import measure, summarize, trials

FIXTURES = Path(__file__).resolve().parents[2] / "crates/rspice-cli/tests/fixtures/cli_release"
PAYLOAD = "0123456789" * 11


def expected(records):
    return b"".join(f"line={i} {PAYLOAD}\n".encode() for i in range(records))


def prepare(root, records):
    # Emit in batches so core storage for a single tick stays bounded when
    # the total volume grows. Include a real analog solve and result export.
    deck = (FIXTURES / "mixed.cir").read_text().replace("1n 6n", "1n 70n 0 1n")
    source = (FIXTURES / "talker.va").read_text().replace(
        "initial begin", "integer i; initial begin").replace(
        '#(1:2:3) $display("t=%0t", $time);',
        f'for(i=0;i<{records};i=i+1) begin if(i%1000 == 0) #1; '
        f'$display("line=%0d {PAYLOAD}", i); end')
    (root / "mixed.cir").write_text(deck, encoding="utf-8")
    (root / "talker.va").write_text(source, encoding="utf-8")


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def sample(exe, records, stdout, capture, candidate, limit=None):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        prepare(root, records)
        command = [exe, "run", "mixed.cir", "--quiet", "--no-store",
                   "--summary", "summary.json", "--timings", "time.json"]
        if capture:
            command.extend(["-o", "out.csv", "-f", "csv"])
        if limit is not None:
            command.extend(["--hdl-output-bytes", str(limit)])
        row = measure(command, root, root / "stdout", root / "stderr")
        require(row["returncode"] == 0, (root / "stderr").read_text(errors="replace")[:2048])
        require((root / "stdout").read_bytes() == stdout, "live output changed")
        summary = json.loads((root / "summary.json").read_bytes())
        timings = json.loads((root / "time.json").read_bytes())
        require(summary["passed"] is True and summary["counts"]["runs"] == 1, "bad verdict")
        analyses = timings["analyses"]
        require(len(analyses) == 1 and analyses[0]["analysis"] == "tran", "wrong analysis")
        row.update(circuit_builds=analyses[0]["circuit_builds"],
                   simulation_s=analyses[0]["transient"]["wall_s"])
        require(row["circuit_builds"] >= 1, "missing build count")
        logs = list(root.glob("*.hdl.log"))
        require(len(logs) == int(capture), "wrong transcript count")
        kept = dropped = 0
        if capture:
            wave = (root / "out.csv").read_bytes()
            require(wave.startswith(b"time,") and wave.count(b"\n") > 2, "missing waveform")
            row["waveform_sha256"] = hashlib.sha256(wave).hexdigest()
            text = (root / "out.hdl.log").read_bytes()
            if limit is None:
                require(text == stdout, "transcript changed")
                kept = len(text)
            else:
                kept = stdout.rfind(b"\n", 0, limit) + 1
                dropped = records - stdout[:kept].count(b"\n")
                require(text.startswith(stdout[:kept] + b"\n=== HDL output truncated"),
                        "truncation split a record or lacked a marker")
        if candidate:
            budget = summary["hdl_output"]["transcript"]
            require(budget["retained_bytes"] == kept and budget["dropped_records"] == dropped
                    and budget["dropped_bytes"] == (len(stdout) - kept if capture else 0),
                    "incorrect output accounting")
            row["transcript"] = budget
        return row


def benchmark(binaries, repeats, sizes):
    result = dict(case="CLI132", machine=platform.platform(),
                  binaries={k: str(v) for k, v in binaries.items()}, cases=[])
    for records in sizes:
        stdout = expected(records)
        for capture in (False, True):
            samples = {label: [] for label in binaries}
            digest = None
            for number, label in trials(repeats):
                row = sample(binaries[label], records, stdout, capture, label == "candidate")
                if capture:
                    digest = digest or row["waveform_sha256"]
                    require(digest == row["waveform_sha256"], "waveform changed")
                if number:
                    samples[label].append(row)
            case = dict(records=records, output_bytes=len(stdout), transcript=capture,
                        stdout_sha256=hashlib.sha256(stdout).hexdigest())
            case.update({label: summarize(rows) for label, rows in samples.items()})
            if capture:
                case["capped_control"] = sample(binaries["candidate"], records, stdout,
                                                True, True, limit=512)
                require(case["capped_control"]["waveform_sha256"] == digest,
                        "truncation changed the waveform")
            result["cases"].append(case)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--large", type=int, default=64000, help="5,000 to 64,000 lines")
    args = parser.parse_args()
    if not 5000 <= args.large <= 64000:
        parser.error("--large must be 5000 to 64000")
    if args.output.exists():
        parser.error("provide a fresh output path for each trial")
    data = benchmark({"baseline": args.baseline.resolve(strict=True),
                      "candidate": args.candidate.resolve(strict=True)},
                     args.repeats, [64, args.large])
    with args.output.open("x", encoding="utf-8") as output:
        json.dump(data, output, indent=2)
        output.write("\n")
