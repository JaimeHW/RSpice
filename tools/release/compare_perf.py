"""CLI130 continued comparison memory trials for 16 probes and a single probe.

python tools/release/compare_perf.py --baseline PATH --candidate PATH --output comparison.json
"""

import argparse
import json
import platform
import struct
import subprocess
import tempfile
from pathlib import Path

from cli_release.benchmark import measure, summarize, trials
from cli_release.runner import digest


PROBES = [f"V(p{i})" for i in range(16)]


def waveform(folder, rows, name, changed):
    """Write the same dense table in two independent wire formats."""
    text = folder / f"{name}.csv"
    raw = folder / f"{name}.raw"
    with text.open("w", encoding="ascii", newline="") as csv, raw.open("wb") as binary:
        csv.write("time," + ",".join(PROBES) + "\n")
        header = ("Title: CLI130\nPlotname: Transient Analysis\nFlags: real double\n"
                  f"No. Variables: 17\nNo. Points: {rows}\nVariables:\n0 time time\n")
        header += "".join(f"{i} {name} voltage\n" for i, name in enumerate(PROBES, 1))
        binary.write((header + "Binary:\n").encode("ascii"))
        pack = struct.Struct("<17d").pack
        for row in range(rows):
            values = [(row + i) % 31 for i in range(16)]
            if changed and row in (rows // 2, rows - 1):
                values[0] += 10
            csv.write(str(row) + "," + ",".join(map(str, values)) + "\n")
            binary.write(pack(row, *values))


def one(executable, folder, extension, select, rows):
    command = [executable, "--config", "clean.toml", "--quiet", "compare",
               f"actual.{extension}", f"golden.{extension}", "--json", "--abstol", "0", "--reltol", "0"]
    if select:
        command += ["--variables", PROBES[0]]
    stdout = folder / "out.json"
    stderr = folder / "error.txt"
    measurement = measure(command, folder, stdout, stderr)
    if measurement["returncode"] != 3:
        raise RuntimeError(f"{command}: {stderr.read_text(encoding='utf8')[:500]}")
    report = json.loads(stdout.read_text(encoding="utf8"))
    expected = [(i, PROBES[0], i % 31 + 10, i % 31) for i in (rows // 2, rows - 1)]
    actual = [(d["index"], d["variable"], d["result"], d["golden"]) for d in report["differences"]]
    if (actual != expected or report["num_points"] != rows or report["num_differences"] != 2
            or report["passed"] or report["max_abs_diff"] != 10):
        raise RuntimeError(f"{command}: unexpected comparison evidence {actual}")
    if "num_signals" in report and report["num_signals"] != (1 if select else 16):
        raise RuntimeError(f"{command}: unexpected signal coverage")
    return measurement


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--rows", nargs="+", type=int, default=[100000, 200000])
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
    if len(set(args.rows)) < 2 or min(args.rows) < 4 or args.repeats < 5:
        parser.error("use at least two different sizes of at least four rows and five measured trials")
    binaries = {key: getattr(args, key).resolve(strict=True) for key in ("baseline", "candidate")}
    if args.output.resolve() in binaries.values():
        parser.error("output must be distinct from both executables")
    identity = {key: dict(sha256=digest(binary), version=subprocess.check_output(
        [binary, "--version"], text=True, timeout=30).strip()) for key, binary in binaries.items()}
    cases = []
    with tempfile.TemporaryDirectory(prefix="rspice-compare-") as temp:
        folder = Path(temp)
        (folder / "clean.toml").write_text("", encoding="utf8")
        for rows in sorted(set(args.rows)):
            waveform(folder, rows, "golden", False)
            waveform(folder, rows, "actual", True)
            for ext in ("csv", "raw"):
                readings = {label: {1: [], 16: []} for label in binaries}
                for n, label in trials(args.repeats):
                    for count in ((16, 1) if n % 2 == 0 else (1, 16)):
                        sample = one(binaries[label], folder, ext, count == 1, rows)
                        if n:
                            readings[label][count].append(dict(round=n, **sample))
                cases.append(dict(rows=rows, format=ext, differences=2, verified=True,
                                  measurements={k: dict(selected=summarize(v[1]), all=summarize(v[16]))
                                                for k, v in readings.items()}))
    growth = {}
    for ext in ("csv", "raw"):
        series = [item["measurements"] for item in cases if item["format"] == ext]
        growth[ext] = {label: {mode: series[-1][label][mode]["median_rss_bytes"]
                             - series[0][label][mode]["median_rss_bytes"] for mode in ("selected", "all")}
                       for label in binaries}
    result = dict(schema="rspice.compare.performance", schema_version=1, check="CLI130",
                  platform=platform.platform(), binaries=identity, repeats=args.repeats,
                  warmups=1, cases=cases, median_rss_growth_bytes=growth)
    with args.output.open("x", encoding="utf8") as report:
        json.dump(result, report, indent=2, allow_nan=False)
        report.write("\n")


if __name__ == "__main__":
    main()
