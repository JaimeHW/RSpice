"""Paired RF workload timings with process peak working sets on Windows.

python tools/rspice-conformance/testdata/rf/benchmark.py BASELINE CANDIDATE --runs 5 --out target/rf-cost.json
Each simulation starts a cold CLI process. Timing excludes result parsing.
"""
import argparse
import ctypes
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import statistics
import subprocess
import tempfile
import time


def decks():
    root = Path(__file__).resolve().parent / "decks"
    read = lambda name: (root / (name + ".cir")).read_text()
    for name in ("pxf_single", "pxf_many", "osc0", "oscd"):
        yield name, read(name), "csv"
    for n in (501, 1001, 2001):
        loop = read("cross").replace("lin 101 1 101", f"lin {n} 1 {n}")
        yield f"cross{n}", loop, "json"
        yield f"none{n}", loop.replace("ctrl 0 -2", "ctrl 0 -1"), "json"
    for n in (64, 128, 256, 512):
        legs = "".join(f"R{i} inp n{i} 1k\nC{i} n{i} 0 {101+(i-1)%64}n\n"
                       for i in range(1, n+1))
        edges = "".join(f"Rx{i} n{i} n{i+1} 10k\n" for i in range(1, n))
        for kind, links in (("fanout", ""), ("coupled", edges)):
            yield f"{kind}{n}", ("RC fanout\nV1 inp 0 SIN(0 1 1k)\n" + legs + links +
                                 ".PSS FUND=1k HARMS=8 POINTS=64 TSTABPERIODS=1\n.end\n"), "csv"
    for n in (1, 4, 8, 16):
        text = read("rg_t").replace("MAXSIDEBAND=1", f"MAXSIDEBAND={n}").replace(
            ".HB 1meg", ".HB 1meg HARMS=40").replace("DEC 2", "DEC 20")
        yield f"fold{n}", text, "csv"
    for n in (4, 32):
        # Parallel devices keep matrix size fixed to isolate stamp overhead.
        bodies = "".join(f"J{i} d g 0 n\n" for i in range(n))
        yield f"devices{n}", read("jhb").replace("J1 d g 0 n\n", bodies).replace(
            "HARMS=4", "HARMS=16").replace("Vd d 0 -2", "Vd d 0 2").replace(
            "SIN(-3", "SIN(-1"), "csv"
    for n in (1, 32):
        cells = "\n".join(f"X{i} in out rfcell r={1000*n}" for i in range(1, n+1))
        yield f"va{n}", """VA RC
V1 in 0 SIN(0 0.7 1meg)
.va "rfcell.va" rfcell
{devices}
C1 out 0 100p
.temp 26.85
.HB 1meg HARMS=16
.PXF LIN 101 1k 400k OUT=V(out) INPUT=V1 INPUTSIDEBAND=0 OUTSIDEBAND=0 MAXSIDEBAND=8
.PNOISE DEC 10 1k 100k OUT=V(out) INPUT=V1 MAXSIDEBAND=8
.end
""".format(devices=cells), "csv"
    yield "disto", read("sq").replace("DISTOF1 1m", "DISTOF1 1m DISTOF2 1m").replace(
        "lin 2 1k 2k", "lin 1001 1k 2k 0.9"), "csv"


def peak_bytes(proc):
    if os.name != "nt":
        return None
    class Counters(ctypes.Structure):
        _fields_ = [("size", ctypes.c_uint32), ("faults", ctypes.c_uint32),
                    ("peak", ctypes.c_size_t), ("rest", ctypes.c_size_t * 7)]
    counters = Counters()
    counters.size = ctypes.sizeof(counters)
    if not ctypes.windll.psapi.GetProcessMemoryInfo(
            ctypes.c_void_p(int(proc._handle)), ctypes.byref(counters), counters.size):
        raise ctypes.WinError()
    return counters.peak


def run(exe, root, fmt, timeout):
    start = time.perf_counter()
    with subprocess.Popen([exe, "--isolated", "run", "work.cir", "--spice-dialect", "best",
                           "-o", "work." + fmt, "-f", fmt], cwd=root, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace") as proc:
        try:
            log, _ = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.communicate()
            return {"error": "timeout"}
        elapsed = time.perf_counter() - start
        if proc.returncode:
            return {"error": log[-500:]}
        match = re.search(r"Simulation complete in ([0-9.]+)s", log)
        return {"wall_s": round(elapsed, 6), "sim_s": float(match[1]) if match else None,
                "peak_bytes": peak_bytes(proc)}


def summary(samples):
    good = [s for s in samples if "error" not in s]
    wall = sorted(s["wall_s"] for s in good)
    if not wall:
        return {"errors": len(samples)}
    return {"errors": len(samples) - len(wall), "wall_median_s": statistics.median(wall),
            "wall_p95_s": wall[math.ceil(.95*len(wall))-1],
            "peak_bytes": max((s["peak_bytes"] or 0 for s in good)) or None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executables", nargs="+", type=Path)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--only", default=".*")
    parser.add_argument("--timeout", type=int, default=180)
    args = parser.parse_args()
    executables = [exe.resolve(strict=True) for exe in args.executables]
    identities = [{"version": subprocess.check_output([exe, "--version"], text=True).strip(),
                   "sha256": hashlib.sha256(exe.read_bytes()).hexdigest()} for exe in executables]
    report = {"platform": platform.platform(), "cpu": platform.processor(), "threads": os.cpu_count(),
              "runs": args.runs, "executables": identities, "cases": {}}
    with tempfile.TemporaryDirectory(prefix="rf-timing-") as tmp:
        root = Path(tmp)
        (root / "rfcell.va").write_bytes((Path(__file__).with_name("decks") / "rfcell.va").read_bytes())
        for name, deck, fmt in decks():
            if not re.fullmatch(args.only, name):
                continue
            (root / "work.cir").write_text(deck)
            runs = [[] for _ in executables]
            for i in range(args.runs):
                order = list(range(len(executables)))
                for j in order if i % 2 == 0 else reversed(order):
                    runs[j].append(run(executables[j], root, fmt, args.timeout))
            report["cases"][name] = [dict(summary(v), samples=v) for v in runs]
            print(name, [summary(v) for v in runs], flush=True)
            args.out.write_text(json.dumps(report, indent=2)+"\n", encoding="utf-8")
    if not report["cases"] or any(item["errors"] for case in report["cases"].values() for item in case):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
