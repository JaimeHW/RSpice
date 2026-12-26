"""Paired local benchmarks. Python 3.10+. Peak working set is Windows-only."""
import argparse
import csv
import ctypes
import math
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time


def decks():
    for n in (512, 1024, 2048, 4096):
        chain = [f"C{i} n{i} n{i+1} 1n" for i in range(n)]
        yield f"chain_{n}", ["V1 n0 0 1", *chain, f"Cg n{n} 0 1n", ".save V(n1)", ".op"]
    ladder = [f"R{i} n{i} n{i+1} 1k" for i in range(512)]
    for points in (1, 501, 1001, 2001):
        yield f"dc_{points}", ["V1 n0 0 1", *ladder, "Rg n512 0 1k",
                               ".save V(n512)", f".dc V1 0 {points-1} 1"]
    for mode, burst in (("burst", " 0 0 0 1"), ("continuous", "")):
        yield mode, [f"V1 a 0 SIN(0 1 1Meg{burst})", "R1 a 0 1k", ".tran 10u 1m", ".save V(a)"]
    n = 1800
    models = [f".model dm{k:04} d(is=1e-14)" for k in range(n)]
    devs = [f"Du{k} d 0 dm{k:04}" for k in range(n)] + [f"D{k} d 0 dm0000" for k in range(3*n)]
    for pos, cards in (("first", models), ("last", models[::-1])):
        yield f"model_{pos}", ["V1 d 0 0.5", *cards, *devs, ".op"]


def peak_mib(proc):
    if sys.platform != "win32":
        return 0
    from ctypes import wintypes

    class Counters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD),
                    ("peak", ctypes.c_size_t), ("rest", ctypes.c_size_t * 7)]
    info = Counters()
    info.cb = ctypes.sizeof(info)
    ok = ctypes.windll.psapi.GetProcessMemoryInfo(
        wintypes.HANDLE(int(proc._handle)), ctypes.byref(info), info.cb)
    return info.peak / 2**20 if ok else 0


def prepare_deck(root, name, lines):
    deck = root / f"{name}.cir"
    deck.write_text("\n".join([f"* {name}", *lines, ".end", ""]), encoding="ascii")


def trial(exe, root, name, lines, index, *, prepared=False):
    deck = root / f"{name}.cir"
    # The caller owns one temporary directory per fixed set of fixtures.
    # Rewriting a deck before launch can delay its first read on Windows.
    if not prepared:
        prepare_deck(root, name, lines)
    out = root / f"{name}-{index}.csv"
    cmd = [exe, "--isolated", "--shipped-limits", "--log-level", "error", "-q",
           "run", deck, "-f", "csv", "-o", out, "--no-store"]
    start = time.perf_counter()
    with subprocess.Popen(cmd, cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as p:
        try:
            _, err = p.communicate(timeout=60)
        except subprocess.TimeoutExpired:
            p.kill()
            p.communicate()
            raise
        ms = 1000 * (time.perf_counter() - start)
        if p.returncode:
            raise RuntimeError(err.decode(errors="replace"))
        peak = peak_mib(p)
    with out.open(encoding="utf-8-sig", newline="") as stream:
        reader = csv.reader(row for row in stream if not row.startswith("#"))
        header = next(reader)
        data = list(reader)
    if not data or not all(math.isfinite(float(row[1])) for row in data):
        raise ValueError(f"{name}: empty or non-finite result")
    if name.startswith("dc_"):
        if header != ["V1", "V(N512)"] or len(data) != int(name[3:]):
            raise ValueError(f"{name}: invalid saved columns or row count")
        for i, (coordinate, value) in enumerate(data):
            if float(coordinate) != i or abs(float(value) - i / 513) > 1e-7:
                raise ValueError(f"{name}: incorrect ladder voltage at {coordinate}")
    if name.startswith("chain_"):
        n = int(name[6:])
        if len(data) != 1 or data[0][0] != "V(N1)" or abs(float(data[0][1]) - n / (1+n)) > 1e-7:
            raise ValueError(f"{name}: incorrect capacitor division")
    if name in ("burst", "continuous"):
        if header != ["time", "V(A)"] or abs(float(data[-1][0]) - .001) > 1e-14:
            raise ValueError(f"{name}: invalid transient grid")
        samples = [(float(t), float(v)) for t, v in data]
        for t, v in samples:
            expected = 0. if name == "burst" and t >= 1e-6 else math.sin(math.tau * 1e6 * t)
            if abs(v - expected) > 1e-8:
                raise ValueError(f"{name}: wrong carrier at {t}")
        if max(abs(v) for t, v in samples if t <= 1e-6) < .99:
            raise ValueError(f"{name}: first cycle missed")
    if name.startswith("model_"):
        current = dict(data)["I(V1)"]
        if abs(float(current) + .01789637925543952) > 1e-10:
            raise ValueError(f"{name}: model current mismatch")
    return ms, peak, len(data), out.stat().st_size, data[-1][-1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rspice", type=Path)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--fresh-inputs", action="store_true",
                        help="rewrite each deck immediately before every launch, as in the original audit")
    args = parser.parse_args()
    exe = args.rspice.resolve(strict=True)
    circuits = list(decks())
    results = {name: [] for name, _ in circuits}
    with tempfile.TemporaryDirectory() as tmp:
        if not args.fresh_inputs:
            for name, lines in circuits:
                prepare_deck(Path(tmp), name, lines)
        for i in range(args.runs + 1):
            for name, lines in (circuits if i % 2 else circuits[::-1]):
                row = trial(exe, Path(tmp), name, lines, i, prepared=not args.fresh_inputs)
                if i:
                    results[name].append(row)
    table = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
    table.writerow(("deck", "median_ms", "median_peak_MiB", "rows", "csv_bytes", "last_value", "trials_ms"))
    for name, runs in results.items():
        elapsed, peaks, counts, sizes, values = zip(*runs)
        if len(set(counts)) != 1 or len(set(values)) != 1:
            raise ValueError(f"{name}: unstable row count or value across trials")
        table.writerow((name, round(statistics.median(elapsed), 2),
                        round(statistics.median(peaks), 2) or "", counts[0], sizes[0],
                        values[0], ",".join(f"{x:.2f}" for x in elapsed)))


if __name__ == "__main__":
    main()
