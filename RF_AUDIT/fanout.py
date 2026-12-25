"""Qualify the RC scaling workloads independently of benchmark process timing.

The exact sinusoidal node phasors solve a complex tridiagonal system. The
continuous decay rates are the eigenvalues of C^(-1/2) G C^(-1/2), counted
by Sturm bisection. Compare every retained node sample and Floquet mode.
"""
import argparse
import cmath
import json
import math
from pathlib import Path
import subprocess
import tempfile

from benchmark import decks


def reference(count, coupled):
    # Multiply nodal equations by 1 kohm. Capacitances become time constants.
    tau = [(101 + i % 64) * 1e-6 for i in range(count)]
    link = 0.1 if coupled else 0.0
    diagonal = [1 + link * ((i > 0) + (i < count-1)) for i in range(count)]
    y = [g + 2j * math.pi * 1000 * t for g, t in zip(diagonal, tau)]
    voltage = [1.0] * count
    for i in range(1, count):
        y[i] -= link * link / y[i-1]
        voltage[i] += link * voltage[i-1] / y[i-1]
    voltage[-1] /= y[-1]
    for i in reversed(range(count-1)):
        voltage[i] = (voltage[i] + link * voltage[i+1]) / y[i]
    rates = [g / t for g, t in zip(diagonal, tau)]
    if not coupled:
        return voltage, sorted(rates)
    off2 = [link**2 / (a*b) for a, b in zip(tau, tau[1:])]
    rows = list(zip(rates[1:], off2))
    expected = []
    for k in range(count):
        low, high = 0.0, (1+4*link) / min(tau)
        for _ in range(44):
            mid = 0.5 * (low + high)
            pivot = rates[0] - mid
            below = int(pivot < 0)
            for diag, off in rows:
                pivot = diag - mid - off / (pivot or -1e-90)
                below += pivot < 0
            if below <= k:
                low = mid
            else:
                high = mid
        expected.append(0.5 * (low + high))
    return voltage, expected


def solve(exe, folder, deck, expected):
    (folder / "network.cir").write_text(deck)
    cmd = [exe, "--isolated", "run", "network.cir", "-f", "json", "-o", "network.json"]
    subprocess.run(cmd, cwd=folder, capture_output=True, timeout=120, check=True)
    doc = json.loads((folder / "network.json").read_text(encoding="utf-8"))
    phasors, rates = expected
    n = len(rates)
    raw = doc["payload"]
    proof = raw["floquetEvidence"]
    if proof["evidence"] != "qualified" or proof["certificate"]["problemOrder"] != n:
        raise ValueError(proof)
    modes = raw["floquetMultipliers"]
    if len(modes) != n or any(not (0 < m["real"] < 1 and abs(m["imaginary"]) < 1e-10) for m in modes):
        raise ValueError("incomplete or nonphysical RC modes")
    observed = sorted(-1000 * math.log(m["real"]) for m in modes)
    rate_error = max(abs(a / b - 1) for a, b in zip(observed, rates))
    time = doc["axes"][0]["values"]["values"]
    phase = [cmath.exp(2j * math.pi * 1000 * t) for t in time]
    signals = {s["descriptor"]["canonicalName"]: s["values"]["samples"] for s in doc["signals"]}
    traces = [signals[f"v(n{i+1})"] for i in range(n)]
    if not (len(time) >= 65 and time[0] == 0 and math.isclose(time[-1], 1e-3)
            and all(len(row) == len(time) and all(map(math.isfinite, row)) for row in traces)):
        raise ValueError("invalid node waveform")
    peak = max(abs(v - (h * z).imag) for row, h in zip(traces, phasors) for v, z in zip(row, phase))
    return dict(samples=len(time), modes=n, max_waveform_v=peak, max_relative_rate_error=rate_error,
                max_backward_error=proof["certificate"]["maxBackwardError"]), (time, traces, observed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    results = {}
    failed = []
    for name, deck, _ in decks():
        if not name.startswith(("fanout", "coupled")):
            continue
        ref = reference(int(name.removeprefix("coupled").removeprefix("fanout")), name.startswith("coupled"))
        with tempfile.TemporaryDirectory(prefix="rf-rc-") as folder:
            before, (t0, v0, r0) = solve(args.baseline.resolve(), Path(folder), deck, ref)
            after, (t1, v1, r1) = solve(args.candidate.resolve(), Path(folder), deck, ref)
        if t0 != t1:
            raise ValueError("different integration grids")
        dv = max(abs(a-b) for p, q in zip(v0, v1) for a, b in zip(p, q))
        dr = max(abs(a/b - 1) for a, b in zip(r0, r1))
        results[name] = dict(baseline=before, candidate=after, max_delta_v=dv, max_relative_rate_delta=dr)
        print(name, after, dv, dr, flush=True)
        if not (dv < 1e-8 and dr < 1e-7 and after["max_waveform_v"] < 1e-3
                and after["max_relative_rate_error"] < 1e-3):
            failed.append(name)
    args.out.write_text(json.dumps(results, indent=2, allow_nan=False) + "\n")
    if failed or len(results) != 8:
        raise ValueError(f"RC qualification failed {failed}")


if __name__ == "__main__":
    main()
