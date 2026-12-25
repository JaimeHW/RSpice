"""Independent numerical probes for RSpice. Python 3.10+, standard library only.

Pass an absolute or relative path to a built rspice executable. The default
exit code is 1 for discrepancies and 2 for incomplete runs. --bench adds
scaling experiments. --out preserves raw files in a new directory.
"""

import argparse
import csv
import json
import math
import re
import shutil
import statistics
import subprocess
import tempfile
from pathlib import Path


def simulate(name, fmt="csv", dialect="best", expect_success=True):
    cmd = [exe, "--isolated", "run", name + ".cir", "--spice-dialect", dialect,
           "-o", name + "." + fmt, "-f", fmt]
    p = subprocess.run(cmd, cwd=root, capture_output=True, encoding="utf-8",
                       errors="replace", timeout=180)
    log = p.stdout + "\n" + p.stderr
    (root / (name + ".log")).write_text(log, encoding="utf-8")
    if p.returncode and expect_success:
        raise RuntimeError(f"{name} failed ({p.returncode})\n{log[-1000:]}")
    return p.returncode, log


def rows(stem):
    with (root / (stem + ".csv")).open(encoding="utf-8-sig", newline="") as f:
        return [r for r in csv.DictReader(f)
                if r and not next(iter(r.values())).startswith("#")]


def value(stem, column, index=0):
    return float(rows(stem)[index][column])


def data(pattern):
    path, = root.glob(pattern)
    return json.loads(path.read_text(encoding="utf-8-sig"))


def check(label, actual, expected, *, atol=0.0, rtol=1e-6, upper=False):
    ok = math.isclose(actual, expected, abs_tol=atol, rel_tol=rtol)
    ok = ok or (upper and math.isfinite(actual) and actual < expected)
    results.append(ok)
    rule = "<=" if upper else "~="
    print(f"{'PASS' if ok else 'FAIL'}  {label:43} {actual: .11g}  {rule} {expected:.11g}")


def run_checks():
    # A few controls independent of the periodic engine.
    for case in ("rc", "sens", "sq"):
        simulate(case)
    check("rc pole (rad/s)", value("rc", "Re(pole(1))"), -1000)
    check("sens divider (V/ohm)", value("sens", "Re(dV(OUT)/d(R2))"), 0.00025)
    for h, target in [(2, 1e-6 / 2), (3, 1e-9 / 4)]:
        check(f"sq DISTO {h}f peak (V)", value("sq", f"Re(peak({h}f1:V(OUT)))"), target)

    for case in ("pac11", "pac01"):
        simulate(case)
        check(case + " PAC Im upper sideband", value(case + ".pac-001", "Im(V(OUT):sb1)"), -0.5)

    simulate("chain")
    for i in (1, 2):
        for kind, column in (("pac", "Re(V(OUT):sb0)"), ("pxf", "Re(H(sb0->sb0))")):
            check(f"chain {kind} H00 MAXSIDEBAND={i-1}", value(f"chain.{kind}-{i:03}", column), 3/8)

    for n in (16, 32):
        case = f"casmix{n}_2"
        simulate(case)
        check(case + " PSS -> PXF H20", value(case + ".pxf-001", "Re(H(sb0->sb2))"), 0, atol=1e-8)

    for case in ("jhb", "jflip", "jpss", "jqpss"):
        simulate(case)
        if case == "jpss":
            # The PSS period includes its right endpoint.
            dc = statistics.mean(float(r["I(VD)"]) for r in rows(case)[:-1])
        elif case == "jqpss":
            dc = next(float(r["Re(I(VD))"]) for r in rows(case) if float(r["frequency"]) == 0)
        else:
            dc = value(case, "Re(I(VD))")
            check(case + " JFET Im fundamental (A)", value(case, "Im(I(VD))", 1), -0.0002)
        check(case + " JFET DC (A)", dc, 0.001005)

    # Direct quadrature of the FM envelope, independent of RSpice's FFT.
    m = 4096
    carrier = -0.5 * math.fsum(math.cos(8 * math.sin(math.tau*i/m)) for i in range(m)) / m
    for case in ("sffmtol", "sffm16"):
        simulate(case)
        r = next(r for r in rows(case) if float(r["tone_index(1)"]) == 1
                 and float(r["tone_index(2)"]) == 0)
        check(case + " QPSS Im carrier (V)", float(r["Im(V(OUT))"]), carrier)

    for case in ("one501", "oneDec", "pone501", "poneDec"):
        simulate(case, "json")
        file = case + (".pstb-001.json" if case.startswith("p") else ".json")
        s = {v["name"]: v["value"].get("value") for v in data(file)["scalars"]}
        check(case + " phase margin (degrees)", s["phase_margin_degrees"], 120, atol=0.1)
        check(case + " unity crossing (Hz)", s["phase_margin_frequency"], 1000*math.sqrt(3), rtol=0.001)

    kt4 = 4 * 1.380649e-23 * 300.15
    for case in ("rg", "rg_t"):
        simulate(case)
        check(case + " HB Im fundamental (V)", value(case + ".hb-001", "Im(V(OUT))", 1), -0.5/math.e)
        check(case + " PNoise PSD (V^2/Hz)", value(case + ".pnoise-001", "output_noise"), kt4*25)
    simulate("rgnoise")
    check("rgnoise NOISE PSD (V^2/Hz)", value("rgnoise", "onoise_spectrum")**2, kt4*25)
    simulate("tiny")
    check("tiny NOISE input ASD (V/sqrt(Hz))", value("tiny", "inoise_spectrum"), math.sqrt(kt4*500)/5e-13)

    for case in ("noise0", "noise1", "osc0", "osc1", "oscd"):
        simulate(case)
    check("noise1 / noise0 stationary power", (value("noise1", "onoise_spectrum") /
          value("noise0", "onoise_spectrum"))**2, 2)
    baseline = value("osc0.pnoise-001", "phase_noise")
    for case in ("osc1", "oscd"):
        check(case + " phase noise rise at 1 kHz (dB)",
              value(case + ".pnoise-001", "phase_noise") - baseline, 10*math.log10(2), atol=0.01)

    for case in ("delay_vss", "delay_gnd"):
        simulate(case, dialect="xyce")
    check("delay_gnd / delay_vss delay PSD (Xyce)", value("delay_gnd.pnoise-001", "output_noise") /
          value("delay_vss.pnoise-001", "output_noise"), 1)
    code, log = simulate("explicit_ref", expect_success=False)
    if code:
        if "output reference node '0' not found" not in log:
            raise RuntimeError(log[-1000:])
        results.append(False)
        print("FAIL  explicit_ref PNoise", log.strip().splitlines()[-1])
    else:
        check("explicit_ref PNoise PSD (V^2/Hz)", value("explicit_ref.pnoise-001", "output_noise"), kt4*25)

    simulate("pass", "json")
    mid = data("pass.json")["signals"][0]["values"]["samples"][1]
    check("pass enforced |S11| at 2.5 GHz", math.hypot(mid["real"], mid["imaginary"]), 1, upper=True)
    simulate("interp", "json")
    ports = data("interp.*.port-noise.json")["payload"]["twoPort"]
    for port in ports:
        # Rn is constant under either the specified scalar interpolation or
        # linear interpolation of input voltage/current covariance.
        check(f"interp Rn at {port['frequency']/1e9:g} GHz (ohm)", port["noiseResistanceOhm"], 5)
    code, log = simulate("shunt", "json", expect_success=False)
    if code:
        if "two-port noise parameters are undefined" not in log:
            raise RuntimeError(log[-1000:])
        print("GAP   shunt singular optimum noise metrics:", log.strip().splitlines()[-1])
    else:
        print("INFO  shunt completed. Inspect matched noise factor, expected 2.")


def benchmark():
    def measure(name, fmt="csv"):
        _, log = simulate(name, fmt)
        return float(re.search(r"Simulation complete in ([0-9.]+)s", log)[1])

    def compare(first, second, fmt="csv"):
        a, b = [], []
        for i in range(3):
            for case in ((first, second) if i % 2 == 0 else (second, first)):
                (a if case == first else b).append(measure(case, fmt))
        for case, v in ((first, a), (second, b)):
            print(f"TIME  {case:22} median {statistics.median(v):.3f} s    {v}")

    compare("pxf_single", "pxf_many")
    left, right = rows("pxf_single.pxf-001"), rows("pxf_many.hbxf-001")
    def phasor(row, key):
        return complex(float(row[f"Re({key})"]), float(row[f"Im({key})"]))
    assert len(left) == len(right) == 101
    assert all(a["output_frequency"] == b["output_frequency"] for a, b in zip(left, right))
    diff = max(abs(phasor(a, "H(sb0->sb0)") - phasor(b, "V(OUT)/V1[sb=+0]"))
               for a, b in zip(left, right))
    check("PXF max central transfer discrepancy", diff, 0, atol=1e-8)

    deck = (root / "cross.cir").read_text()
    for n in (501, 1001, 2001):
        high = deck.replace("lin 101 1 101", f"lin {n} 1 {n}")
        (root / f"cross{n}.cir").write_text(high)
        (root / f"none{n}.cir").write_text(high.replace("ctrl 0 -2", "ctrl 0 -1"))
        compare(f"cross{n}", f"none{n}", "json")

    for n in (64, 128, 256, 512):
        name = f"fanout{n}"
        legs = "".join(f"R{i} inp n{i} 1k\nC{i} n{i} 0 {101+(i-1)%64}n\n" for i in range(1, n+1))
        (root / (name + ".cir")).write_text("RC fanout\nV1 inp 0 SIN(0 1 1k)\n" + legs +
            ".PSS FUND=1k HARMS=8 POINTS=64 TSTABPERIODS=1\n.end\n")
        times = [measure(name) for _ in range(3)]
        print(f"TIME  {name:22} median {statistics.median(times):.3f} s    {times}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--out", type=Path, help="new directory to keep decks and generated results")
    parser.add_argument("--bench", action="store_true")
    args = parser.parse_args()
    exe = args.executable.resolve(strict=True)
    print(subprocess.check_output([exe, "--version"], text=True).strip())
    results = []
    with tempfile.TemporaryDirectory(prefix="rf-probes-") as tmp:
        root = args.out.resolve() if args.out else Path(tmp) / "run"
        shutil.copytree(Path(__file__).resolve().parent / "decks", root)
        try:
            run_checks()
            if args.bench:
                benchmark()
        except Exception as e:
            print(f"INCOMPLETE  {type(e).__name__}  {e}")
            raise SystemExit(2) from e
    print(f"{sum(results)} passed, {results.count(False)} failed (checks, not distinct defects)")
    raise SystemExit(int(not all(results)))
