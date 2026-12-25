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


HERE = Path(__file__).resolve().parent
IDS = {f"R{i:02}" for i in range(1, 45)} | {"G01", "G02"}


def inventory(path):
    with path.open(encoding="utf-8-sig", newline="") as source:
        items = list(csv.DictReader(source, delimiter="\t"))
    rules = {item["metric"]: item for item in items}
    if len(items) != len(IDS) or len(rules) != len(IDS) or {v["case"] for v in items} != IDS:
        raise ValueError("RF manifest requires one unique metric per case R01-R44 and G01-G02")
    return rules


rules = inventory(HERE / "REGRESSIONS.tsv")
results = {}


def record(label, passed, detail):
    case = rules[label]["case"]
    if case in results:
        raise ValueError(f"duplicate result {case}")
    results[case] = passed
    print(f"{'PASS' if passed else 'FAIL'} {case}  {label:43} {detail}", flush=True)


def finite(value):
    x = float(value)
    if not math.isfinite(x):
        raise ValueError(f"nonfinite sample {value!r}")
    return x


def series(stem, key, frequencies):
    samples = rows(stem)
    if len(samples) != len(frequencies):
        raise ValueError(f"{stem}: expected {len(frequencies)} samples, got {len(samples)}")
    values = []
    for row, freq in zip(samples, frequencies, strict=True):
        if not math.isclose(finite(next(iter(row.values()))), freq, rel_tol=1e-12):
            raise ValueError(f"{stem}: unexpected frequency, wanted {freq}")
        if key in row:
            values.append(finite(row[key]))
        else:
            values.append(complex(finite(row[f"Re({key})"]), finite(row[f"Im({key})"])))
    return values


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
    return finite(rows(stem)[index][column])


def require_units(stem, expected):
    with (root / (stem + ".csv")).open(encoding="utf-8-sig", newline="") as source:
        metadata, = [json.loads(row[1]) for row in csv.reader(source)
                     if row and row[0] == "# RSpiceTableLayoutV2"]
    units = {column["name"]: column["unit"] for column in metadata["columns"]}
    for name, unit in expected.items():
        if units.get(name) != unit:
            raise ValueError(f"{stem}: wrong or missing unit for {name}")


def data(pattern):
    path, = root.glob(pattern)
    return json.loads(path.read_text(encoding="utf-8-sig"))


def check(label, actual, expected, *, atol=0.0, rtol=1e-6, upper=False):
    rule = rules[label]
    target = finite(rule["target"])
    if (not math.isclose(expected.real if expected.real else expected.imag, target, rel_tol=1e-9)
            or float(rule["abs_tol"]) != atol or float(rule["rel_tol"]) != rtol
            or rule["comparison"] != ("<=" if upper else "~=")):
        raise ValueError(f"{label}: independent oracle disagrees with manifest")
    values = actual if isinstance(actual, list) else [actual]
    if not values:
        raise ValueError(f"{label}: no samples")
    for v in values:
        finite(abs(v))
    worst = max(values) if upper else max(values, key=lambda v: abs(v - expected))
    ok = all((upper and v <= expected) or abs(v - expected) <= max(atol, rtol * abs(expected))
             for v in values)
    record(label, ok, f"{worst:.11g}  {rule['comparison']} {expected:.11g}")


def run_checks():
    # A few controls independent of the periodic engine.
    for case in ("rc", "sens", "sq"):
        simulate(case)
    check("rc pole (rad/s)", value("rc", "Re(pole(1))"), -1000)
    check("sens divider (V/ohm)", value("sens", "Re(dV(OUT)/d(R2))"), 0.00025)
    for h, target in [(2, 1e-6 / 2), (3, 1e-9 / 4)]:
        check(f"sq DISTO {h}f peak (V)", series("sq", f"peak({h}f1:V(OUT))", [1000 + i*1000/3 for i in range(4)]), target)

    for case in ("pac11", "pac01"):
        simulate(case)
        check(case + " PAC Im upper sideband", series(case + ".pac-001", "V(OUT):sb1", [1e4, 2e4]), -0.5j)

    simulate("chain")
    for i in (1, 2):
        for kind, column in (("pac", "Re(V(OUT):sb0)"), ("pxf", "Re(H(sb0->sb0))")):
            check(f"chain {kind} H00 MAXSIDEBAND={i-1}", series(f"chain.{kind}-{i:03}", column[3:-1], [1e4, 2e4]), 3/8)

    for n in (16, 32):
        case = f"casmix{n}_2"
        simulate(case)
        check(case + " PSS -> PXF H20", series(case + ".pxf-001", "H(sb0->sb2)", [10, 20]), 0, atol=1e-8)

    for case in ("jhb", "jflip", "jpss", "jqpss"):
        simulate(case)
        if case == "jpss":
            # The PSS period includes its right endpoint.
            dc = statistics.mean(float(r["I(VD)"]) for r in rows(case)[:-1])
        elif case == "jqpss":
            dc = next(float(r["Re(I(VD))"]) for r in rows(case) if float(r["frequency"]) == 0)
        else:
            dc = value(case, "Re(I(VD))")
            check(case + " JFET Im fundamental (A)", complex(value(case, "Re(I(VD))", 1), value(case, "Im(I(VD))", 1)), -0.0002j)
        check(case + " JFET DC (A)", dc, 0.001005)

    # Direct quadrature of the FM envelope, independent of RSpice's FFT.
    m = 4096
    carrier = -0.5 * math.fsum(math.cos(8 * math.sin(math.tau*i/m)) for i in range(m)) / m
    for case in ("sffmtol", "sffm16"):
        simulate(case)
        r, = [r for r in rows(case) if finite(r["tone_index(1)"]) == 1
              and finite(r["tone_index(2)"]) == 0]
        check(case + " QPSS Im carrier (V)", complex(finite(r["Re(V(OUT))"]), finite(r["Im(V(OUT))"])), carrier * 1j)

    for case in ("one501", "oneDec", "pone501", "poneDec"):
        simulate(case, "json")
        file = case + (".pstb-001.json" if case.startswith("p") else ".json")
        s = {v["name"]: v["value"].get("value") for v in data(file)["scalars"]}
        check(case + " phase margin (degrees)", s["phase_margin_degrees"], 120, atol=0.1)
        check(case + " unity crossing (Hz)", s["phase_margin_frequency"], 1000*math.sqrt(3), rtol=0.001)

    offsets = [1e3, math.sqrt(1e7), 1e4]
    kt4 = 4 * 1.380649e-23 * 300.15
    for case in ("rg", "rg_t"):
        simulate(case)
        check(case + " HB Im fundamental (V)", value(case + ".hb-001", "Im(V(OUT))", 1), -0.5/math.e)
        check(case + " PNoise PSD (V^2/Hz)", series(case + ".pnoise-001", "output_noise", offsets), kt4*25)
    simulate("rgnoise")
    check("rgnoise NOISE PSD (V^2/Hz)", [v**2 for v in series("rgnoise", "onoise_spectrum", [1e3, 2e3])], kt4*25)
    simulate("tiny")
    check("tiny NOISE input ASD (V/sqrt(Hz))", series("tiny", "inoise_spectrum", [1e3, 2e3]), math.sqrt(kt4*500)/5e-13)

    require_units("tiny", {k: "V/sqrt(Hz)" for k in ("inoise_spectrum", "onoise_spectrum")})
    # A null at every frequency has an output spectrum but no finite referral.
    (root / "null.cir").write_text(
        "Disconnected source\nV1 in 0 AC 1\nR1 in 0 1k\nR2 out 0 1k\n"
        ".noise V(out) V1 LIN 2 1k 2k\n.end\n")
    simulate("null")
    if ("inoise_spectrum" in rows("null")[0] or not all(
            math.isclose(x**2, kt4*1e3, rel_tol=1e-6)
            for x in series("null", "onoise_spectrum", [1e3, 2e3]))):
        raise ValueError("transfer null: lost output or fabricated input")
    for dialect in ("ngspice", "xyce"):
        name = "tiny_" + dialect
        shutil.copyfile(root / "tiny.cir", root / (name + ".cir"))
        simulate(name, dialect=dialect)
        if not all(math.isclose(v, math.sqrt(kt4*500)/1e-10, rel_tol=1e-6)
                   for v in series(name, "inoise_spectrum", [1e3, 2e3])):
            raise ValueError(f"{dialect}: noise compatibility floor changed")
    for case in ("noise0", "noise1", "osc0", "osc1", "oscd"):
        simulate(case)
    noise_freqs = [1e3, 1e4, 1e5]
    check("noise1 / noise0 stationary power",
          [(a/b)**2 for a,b in zip(series("noise1", "onoise_spectrum", noise_freqs),
                                    series("noise0", "onoise_spectrum", noise_freqs), strict=True)], 2)
    baseline = series("osc0.pnoise-001", "phase_noise", noise_freqs)[0]
    for case in ("osc1", "oscd"):
        check(case + " phase noise rise at 1 kHz (dB)",
              series(case + ".pnoise-001", "phase_noise", noise_freqs)[0] - baseline, 10*math.log10(2), atol=0.01)

    for case in ("delay_vss", "delay_gnd"):
        simulate(case, dialect="xyce")
    check("delay_gnd / delay_vss delay PSD (Xyce)", [a/b for a,b in zip(series("delay_gnd.pnoise-001", "output_noise", offsets),
          series("delay_vss.pnoise-001", "output_noise", offsets), strict=True)], 1)
    code, log = simulate("explicit_ref", expect_success=False)
    if code:
        if "output reference node '0' not found" not in log:
            raise RuntimeError(log[-1000:])
        record("explicit_ref PNoise PSD (V^2/Hz)", False, "ground was rejected")
    else:
        check("explicit_ref PNoise PSD (V^2/Hz)", series("explicit_ref.pnoise-001", "output_noise", offsets), kt4*25)

    simulate("pass", "json")
    samples = data("pass.json")["signals"][0]["values"]["samples"]
    if len(samples) != 3:
        raise ValueError("R40: expected both knots and an interior point")
    check("pass enforced |S11| at 2.5 GHz",
          [math.hypot(finite(v["real"]), finite(v["imaginary"])) for v in samples],
          1, upper=True)
    simulate("interp", "json")
    ports = data("interp.*.port-noise.json")["payload"]["twoPort"]
    if [p["frequency"] for p in ports] != [1e9, 1.5e9, 2e9]:
        raise ValueError("R41-R43: missing or shifted frequency")
    for port in ports:
        # Rn is constant under either the specified scalar interpolation or
        # linear interpolation of input voltage/current covariance.
        check(f"interp Rn at {port['frequency']/1e9:g} GHz (ohm)", port["noiseResistanceOhm"], 5)
    simulate("shunt", "json")
    shunt = data("shunt.*.port-noise.json")["payload"]["twoPort"]
    if ([p["frequency"] for p in shunt] != [1e9, 1.5e9, 2e9]
            or any(p["optimumUnavailable"] != "infiniteSourceConductance"
                   or p["optimumSourceReflection"] is not None
                   or p["minimumNoiseFactor"] is not None for p in shunt)):
        raise ValueError("G01: missing shunt points or misleading optimum")
    check("shunt matched noise factor at 290 K", [p["noiseFactor"] for p in shunt], 2)
    for i, guide in enumerate(("README.md", "crates/rspice-core/README.md")):
        name = f"guide{i}"
        document = (HERE.parent / guide).read_text(encoding="utf-8")
        deck, = re.findall(r"```spice\n(\* Periodic loop gain\n.*?\.end)\n```", document, re.S)
        (root / (name + ".cir")).write_text(deck+"\n", encoding="utf-8")
        simulate(name, "json")
        scalars = data(name + ".pstb-001.json")["scalars"]
        margin, = [x["value"]["value"] for x in scalars if x["name"] == "phase_margin_degrees"]
        if (abs(finite(margin) - 120) > .1 or
                not data(name + ".pss-001.json")["payload"]["floquetEvidence"]):
            raise ValueError(f"G02: {guide} lacks margins or PSS evidence")
    record("PSTB examples in both READMEs", True, "executed both guides")
    simulate("pxf_single")
    simulate("pxf_many")
    left, right = rows("pxf_single.pxf-001"), rows("pxf_many.hbxf-001")
    def phasor(row, key):
        return complex(finite(row[f"Re({key})"]), finite(row[f"Im({key})"]))
    if len(left) != 101 or len(right) != 101 or any(
            not math.isclose(finite(row["output_frequency"]), 1000 + i*3990, rel_tol=1e-12)
            for sweep in (left, right) for i, row in enumerate(sweep)):
        raise ValueError("R44: missing or shifted frequencies")
    diff = max(abs(phasor(a, "H(sb0->sb0)") - phasor(b, "V(OUT)/V1[sb=+0]"))
               for a, b in zip(left, right))
    check("PXF max central transfer discrepancy", diff, 0, atol=1e-8)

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
    if results.keys() != IDS:
        print("INCOMPLETE", sorted(IDS - results.keys()))
        raise SystemExit(2)
    print(f"{sum(results.values())} passed, {len(IDS)-sum(results.values())} failed")
    raise SystemExit(int(not all(results.values())))
