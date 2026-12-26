"""Qualify two three-stage RC rings with transient, autonomous PSS and PNoise.

Run with Python 3.10+ and an rspice CLI path, optionally --out report.json.
Both use noiseless behavioral inverters. The exact ring adds a shared radial
amplitude limiter. Each stage obeys (u is the preceding voltage)

    RC dv/dt = -v - 2u + (1 - 2 sum(v²)/(3 A²)) v / 2.

The common mode decays. In the zero-sum plane the linear flow rotates at
sqrt(3)/RC and the radial term vanishes on sum(v²) = 3 A²/2. The phase
gradient is tangent to this circle, with squared norm 2/(3 A²). Independent
one-sided 4kT/R current spectra therefore give SSB phase noise
L(f) = (4kT/R)/(3 A² (2πf C)²) well beyond the thermal linewidth.

The second ring uses local -A*tanh(2.4u/A) inverters. Compare its frequency
with settled transient crossings only. These are synthetic model corners,
not measured process data or a transistor-level qualification.
"""

import argparse
import csv
import json
import math
from pathlib import Path
import subprocess
import tempfile


def circuit(kind, r, c, load, a, temp):
    lines = [f"Three-stage {kind} ring", f".options temp={temp} reltol=1e-5"]
    for i, prev in [(1, 3), (2, 1), (3, 2)]:
        lines += [f"R{i} n{i} 0 {r}", f"C{i} n{i} 0 {c}"]
        if load:
            lines.append(f"CL{i} n{i} 0 {load}")
        if kind == "exact":
            radius = "(v(n1)*v(n1)+v(n2)*v(n2)+v(n3)*v(n3))"
            law = f"2*v(n{prev})+(2*{radius}/{3*a*a}-1)*v(n{i})/2"
        else:
            law = f"{a}*tanh(2.4*v(n{prev})/{a})"
        lines.append(f"B{i} n{i} 0 I=({law})/{r}")
    # The startup kick is outside both the shooting interval and measured tail.
    scale = r * (c + load)
    lines.append(f"Istart 0 n1 pulse(0 {a/r} {6*scale} {scale/100} {scale/100} {scale/5} 1)")
    return "\n".join(lines) + "\n"


def simulate(exe, root, name, deck):
    (root / (name + ".cir")).write_text(deck + ".end\n", encoding="ascii")
    proc = subprocess.run(
        [exe, "--isolated", "run", name + ".cir", "--spice-dialect", "best",
         "-o", name + ".csv", "-f", "csv"],
        cwd=root, timeout=30, capture_output=True, encoding="utf-8", errors="replace")
    if proc.returncode:
        raise ValueError(f"{name} exited {proc.returncode}: {(proc.stdout + proc.stderr)[-700:]}")


def read(path, columns):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        data = [tuple(float(row[k]) for k in columns) for row in csv.DictReader(stream)
                if row and not next(iter(row.values())).startswith("#")]
    if (not data or any(not math.isfinite(x) for row in data for x in row)
            or any(b[0] <= a[0] for a, b in zip(data, data[1:]))):
        raise ValueError(f"{path.name}: missing, non-finite or unordered data")
    return data


def qualify(exe, root, kind, r, c, load, a, temp):
    deck = circuit(kind, r, c, load, a, temp)
    period = math.tau * r * (c + load) / math.sqrt(3)
    step = period / 512
    simulate(exe, root, "tran", deck + f".tran {step} {30*period} 0 {step}\n")
    trace = read(root / "tran.csv", ["time", "V(N1)"])
    crossings = [t - v*(s-t)/(w-v) for (t, v), (s, w) in zip(trace, trace[1:])
                 if t > 20*period and v <= 0 < w]
    if len(crossings) < 8:
        raise ValueError("insufficient settled transient cycles")
    freq = (len(crossings)-1)/(crossings[-1]-crossings[0])
    scatter = max(abs((v-u)*freq-1) for u, v in zip(crossings, crossings[1:]))
    analysis = (f".PSS AUTONOMOUS=TRUE PERIODGUESS={1.02*period} TSTABPERIODS=24 "
                "MAXITER=60 DAMPING=0.8 MAXPERIODCHANGE=0.05 POINTS=256\n")
    if kind == "exact":
        analysis += ".PNOISE DEC 1 1k 100k OUT=V(n1)\n"
    simulate(exe, root, "orbit", deck + analysis)
    filename = "orbit.pss-001.csv" if kind == "exact" else "orbit.csv"
    orbit = read(root / filename, ["time", "V(N1)", "V(N2)", "V(N3)"])
    if len(orbit) < 257 or orbit[0][0] != 0 or max(x[1] for x in orbit) < a/4:
        raise ValueError("missing, undersampled or collapsed PSS orbit")
    pss_freq = 1 / orbit[-1][0]
    result = dict(model=kind, temp_c=temp, resistance_ohm=r, capacitance_f=c,
                  load_f=load, amplitude_control_v=a, tran_samples=len(trace),
                  pss_samples=len(orbit), transient_hz=freq, pss_hz=pss_freq,
                  period_scatter=scatter, transient_relative_error=abs(pss_freq/freq-1))
    passed = scatter < 1e-4 and result["transient_relative_error"] < 1e-3
    if kind == "exact":
        _, x, y, z = orbit[0]
        phi = math.atan2((z-y)/math.sqrt(3), x)
        error = max(abs(v/a-math.cos(phi + math.tau*(t/period+j/3)))
                    for t, *values in orbit for j, v in enumerate(values))
        noise = read(root / "orbit.pnoise-001.csv",
                     ["offset_frequency", "phase_noise", "output_noise"])
        result.update(exact_hz=1/period, waveform_peak_error_relative=error,
                      pss_relative_error=abs(pss_freq*period-1), offsets=[])
        passed &= error < 1e-3 and max(abs(freq*period-1), abs(pss_freq*period-1)) < 1e-3
        for f, (offset, phase, output) in zip([1e3, 1e4, 1e5], noise, strict=True):
            ssb = 4*1.380649e-23*(temp+273.15)/r/(3*(math.tau*f*(c+load)*a)**2)
            expected = 10*math.log10(ssb)
            ratio = output / (ssb*a*a/2)
            result["offsets"].append(dict(hz=offset, exact_dbc_hz=expected,
                                           phase_dbc_hz=phase, output_v2_hz=output,
                                           output_relative_error=abs(ratio-1)))
            passed &= (math.isclose(f, offset, rel_tol=1e-12)
                       and abs(phase-expected) < .01 and abs(ratio-1) < .0025)
    result["passed"] = passed
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    executable = args.executable.resolve(strict=True)
    report = []
    for model, r, c, load, a, temp in [
        ("exact", 1000, 1e-9, 0, 1.0, 27),
        ("exact", 800, .9e-9, 0, 1.1, -40),
        ("exact", 1200, 1.1e-9, 100e-12, .9, 125),
        ("tanh", 1000, 1e-9, 0, 1.0, 27),
    ]:
        with tempfile.TemporaryDirectory(prefix="rf-ring-") as tmp:
            try:
                row = qualify(executable, Path(tmp), model, r, c, load, a, temp)
            except (ValueError, KeyError, OSError, subprocess.TimeoutExpired) as exc:
                row = dict(model=model, temp_c=temp, passed=False, error=str(exc))
            print(json.dumps(row, allow_nan=False), flush=True)
            report.append(row)
    if args.out:
        args.out.write_text(json.dumps(report, indent=2, allow_nan=False)+"\n", encoding="utf-8")
    if not all(row["passed"] for row in report):
        raise SystemExit(1)
