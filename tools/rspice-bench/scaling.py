"""Measure CLI scaling with analytical checks on every CSV export (Python 3.10+)."""

import argparse
import csv
import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


SIZES = {
    "ac": (8000, 16000, 32000),
    "noise": (8000, 16000, 32000),
    "dc_save": (1, 20, 100, 200),
    "labels": (10, 300, 1500),
    "fanout": (100, 1000, 10000),
}


def write_case(directory, case, n):
    lines = [f"* {case} {n}"]
    if case in ("ac", "noise"):
        lines.append("VIN in 0 AC 1")
        lines.extend(f"R{i:05} in out {n}k" for i in range(n))
        lines.append("Rload out 0 1k")
        analysis = ".ac" if case == "ac" else ".noise V(out) VIN"
        lines.append(f"{analysis} lin 2 1000 2000")
    elif case == "dc_save":
        lines.append("V1 a 0 0")
        lines.extend(f"R{i} a 0 1Meg" for i in range(1, 10001))
        lines.append(".save " + " ".join(f"I(R{i})" for i in range(1, n + 1)))
        lines.append(".dc V1 0 1 .05")
    elif case == "labels":
        lines.append("VIN in 0 AC 1")
        lines.extend(f"R{i} in N{i} 1k\nC{i} N{i} 0 1u" for i in range(100))
        lines.append(f".ac lin {n} 10 1000")
    elif case == "fanout":
        (directory / "bank.vams").write_text(
            "`timescale 1ns/1ps\nmodule bank(a,y);\ninout a,y; electrical a,y;\n"
            "reg clk=0; integer n=0;\ninitial begin repeat (32) #1 clk=!clk; end\n"
            + "always @(posedge clk) n=n+1;\n" * n
            + f"analog V(y)<+n/{n}.0;\nendmodule\n", encoding="ascii")
        lines.extend(['.va "bank.vams" module=bank', "X1 a y bank", "Va a 0 0",
                      "R1 y 0 1k", ".tran 0.25n 33n 0 0.25n"])
    (directory / "case.cir").write_text("\n".join(lines + [".end", ""]), encoding="ascii")


def expected(case, n):
    if case == "fanout":
        yield ["time", "V(A)", "V(Y)", "I(VA)", "I(R1)"]
    elif case == "dc_save":
        yield ["V1"] + [f"I(R{i})" for i in range(1, n + 1)]
        for step in range(21):
            voltage = step / 20
            yield [voltage] + [voltage / 1e6] * n
    elif case == "noise":
        # The two 1 kOhm divider arms are in parallel for thermal noise.
        density = math.sqrt(4 * 1.380649e-23 * 300.15 * 500)
        yield ["frequency", "onoise_spectrum", "inoise_spectrum"]
        for hz in (1000, 2000):
            yield [hz, density, 2 * density]
    else:
        nodes = ["V(OUT)"] if case == "ac" else [f"V(N{i})" for i in range(100)]
        signals = ["V(IN)", *nodes, "I(VIN)"]
        yield ["frequency"] + [f"{part}({s})" for s in signals for part in ("Re", "Im")]
        if case == "ac":
            for hz in (1000, 2000):
                yield [hz, 1, 0, 0.5, 0, -0.0005, 0]
        else:
            for i in range(n):
                hz = 10 + 990 * i / (n - 1)
                gain = 1 / (1 + 2j * math.pi * hz * 0.001)
                current = 100 * (gain - 1) / 1000
                yield [hz, 1, 0] + [gain.real, gain.imag] * 100 + [current.real, current.imag]


def check_row(row, values, line):
    for actual, wanted in zip(row, values, strict=True):
        if not math.isclose(float(actual), wanted, rel_tol=1e-9, abs_tol=1e-20):
            raise ValueError(f"CSV row {line}: got {actual}, expected {wanted}")


def check_output(path, case, n):
    with path.open(encoding="utf-8-sig", newline="") as file:
        rows = csv.reader(line for line in file if not line.startswith("#"))
        reference = expected(case, n)
        if next(rows, None) != next(reference):
            raise ValueError(f"{case} {n}: missing or incorrect CSV header")
        if case != "fanout":
            for line, (row, values) in enumerate(zip(rows, reference, strict=True), 2):
                check_row(row, values, line)
            return

        # The analog solution at a clock edge precedes its digital update.
        previous = None
        for line, row in enumerate(rows, 2):
            ns = round(float(row[0]) * 1e9, 9)
            valid = ns == 0 if previous is None else 0 < ns - previous <= 0.250000001
            if not valid:
                raise ValueError(f"invalid transient step at {ns} ns")
            edges = sum(ns > edge for edge in range(1, 32, 2))
            check_row(row[1:], [0, edges, 0, edges / 1000], line)
            previous = ns
        if previous != 33:
            raise ValueError("incomplete fanout transient")


def measure(exe, directory, case, n):
    output = directory / "out.csv"
    output.unlink(missing_ok=True)
    command = [exe, "run", "-q", "case.cir", "--no-store", "-f", "csv", "-o", output.name]
    start = time.perf_counter()
    subprocess.run(command, cwd=directory, check=True, timeout=180, stdout=subprocess.PIPE)
    elapsed = (time.perf_counter() - start) * 1000
    check_output(output, case, n)
    return elapsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--compare", type=Path, help="second CLI to time in alternating order")
    parser.add_argument("--case", choices=SIZES, action="append")
    parser.add_argument("--small", action="store_true", help="first size of each selected case")
    parser.add_argument("--samples", type=int, default=5)
    args = parser.parse_args()
    if args.samples < 5:
        parser.error("use at least five samples")
    exes = [p.resolve(strict=True) for p in (args.exe, args.compare) if p]
    versions = [subprocess.check_output([exe, "--version"], text=True).strip() for exe in exes]
    with tempfile.TemporaryDirectory(prefix="rspice-scaling-") as tmp:
        directory = Path(tmp)
        for case in args.case or SIZES:
            for size in SIZES[case][:1] if args.small else SIZES[case]:
                write_case(directory, case, size)
                times = [[] for _ in exes]
                for trial in range(args.samples + 1):
                    order = range(len(exes))
                    for i in (order if trial % 2 else reversed(order)):
                        elapsed = measure(exes[i], directory, case, size)
                        if trial:
                            times[i].append(elapsed)
                for exe, version, samples in zip(exes, versions, times):
                    print(json.dumps(dict(case=case, size=size, exe=str(exe), version=version,
                                          median_ms=round(statistics.median(samples), 3),
                                          samples_ms=[round(t, 3) for t in samples])), flush=True)


if __name__ == "__main__":
    main()
