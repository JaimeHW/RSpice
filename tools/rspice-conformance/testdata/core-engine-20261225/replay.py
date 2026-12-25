"""Black-box SPICE audit. Run with Python 3.10+ and a path to rspice.

Each check invokes the isolated CLI on a fresh deck. --keep DIR retains all
the decks, stdout, stderr and CSV files in a new directory. The TSV goes to
stdout. Exit 1 indicates at least one failed check. REVIEW rows are descriptive.
"""
import argparse
import csv
import math
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def simulate(exe, folder, name, body):
    deck = folder / (name + ".cir")
    out = deck.with_suffix(".csv")
    deck.write_text(f"* {name}\n{body.strip()}\n.end\n", encoding="ascii")
    result = subprocess.run(
        [exe, "--isolated", "run", deck, "-f", "csv", "-o", out, "--no-store"],
        cwd=folder, timeout=60, capture_output=True, text=True, encoding="utf-8",
        errors="replace",
    )
    deck.with_suffix(".stdout").write_text(result.stdout, encoding="utf-8")
    deck.with_suffix(".stderr").write_text(result.stderr, encoding="utf-8")
    if result.returncode:
        return result, [], {}
    with out.open(encoding="utf-8-sig", newline="") as stream:
        rows = list(csv.DictReader(line for line in stream if not line.startswith("#")))
    if not rows:
        raise ValueError("empty output")
    op = {row["signal"]: float(row["value"]) for row in rows if "signal" in row}
    return result, rows, op


def cases():
    # Tuples contain a deck, a reader of (table, operating point, stdout),
    # expected values and absolute tolerances. None represents a diagnostic.
    def op(*names):
        return lambda rows, data, log: tuple(data[n] for n in names)

    def col(key, index=0):
        return lambda rows, data, log: (float(rows[index][key]),)

    def measures(rows, data, log):
        return tuple(float(re.search(rf"(?im)^\s*{key}\s*=\s*(\S+)", log)[1])
                     for key in ("AV", "RMS"))

    divider = "V1 a 0 1\nC1 a out 1n\nC2 out 0 1n\n"
    loaded = "V1 i 0 1\nR1 i a 1\nC1 a out 1n\nC2 out 0 1n\n"
    for suffix, dev in [("g", "G1 a 0 out 0 1"), ("b", "B1 a 0 I=V(out)")]:
        yield "01_kcl_" + suffix, loaded + dev + "\n.op", (
            lambda r, d, s: (1 - d["V(A)"] - d["V(OUT)"],)), (0.,), 1e-9
    for name, option in [("reuse", ""), ("restart", " restart=yes")]:
        yield "02_" + name, divider + ".dc V1 1 2 1" + option, (
            lambda r, d, s: tuple(float(row["V(OUT)"]) for row in r)), (.5, 1.), 1e-7
    yield "02_op", divider + ".op", op("V(OUT)"), (.5,), 1e-7

    exp = "I1 0 a EXP(0 1m 100u 0.1n 100u 1.1n)\nC1 a 0 1p\nR1 a 0 100G\n.save V(a)"
    # Convolution with the 100 ms decay of the load.
    def tail(tau):
        return (math.exp(-.0009 / .1) - math.exp(-.0009 / tau)) / (1 / tau - 10)
    final = (1e-3 / 1e-12) * (tail(1.1e-9) - tail(.1e-9))
    for name, opts in [("auto", ".tran 0 1m"), ("explicit", ".tran 10u 1m"),
                       ("tight", ".options reltol=1e-6 trtol=1\n.tran 0 1m"),
                       ("bounded", ".options reltol=1e-6 trtol=1\n.tran 0 1m 0 10n")]:
        yield "03_exp_" + name, exp + "\n" + opts, col("V(A)", -1), (final,), .005

    for name, source, rms in [
        ("am", "AM(0 1 0.5 1k 1.024Meg)", .75),
        ("zero_depth", "AM(0 1 0 1k 1.024Meg)", math.sqrt(.5)),
        ("sin", "SIN(0 1 1.024Meg)", math.sqrt(.5)),
        ("sffm_td", "SFFM(0 1 1.024Meg 0 1k 2m)", math.sqrt(.5)),
        ("sffm", "SFFM(0 1 1.024Meg 0 1k)", math.sqrt(.5)),
        ("negative_freq", "SIN(0 1 -1.024Meg)", math.sqrt(.5)),
        ("negative_amp", "SIN(0 -1 1.024Meg)", math.sqrt(.5)),
    ]:
        step = "10u" if name.startswith("negative") else "0"
        body = (f"V1 a 0 {source}\nR1 a 0 1k\n.tran {step} 1m\n"
                ".meas tran av AVG v(a)\n.meas tran rms RMS v(a)")
        yield "04_" + name, body, measures, (0., rms), .003

    for part, val, expect in [("Rser", "1k", -.0015), ("Rpar", "1k", -.006),
                              ("Cpar", "1u", -2 * math.pi * 1e3 * 3e-6)]:
        ac = part == "Cpar"
        v = "AC 1" if ac else "1"
        body = [f"V1 a 0 {v}", f"V2 b 0 {v}", f"R1 a 0 1k {part}={val} M=3"]
        body.extend(f"R{i} b 0 1k {part}={val}" for i in (2, 3, 4))
        body.append(".ac lin 1 1k 1k" if ac else ".op")
        reader = (lambda r, d, s: tuple(float(r[0][f"Im(I(V{i}))"]) for i in (1, 2))) if ac else op("I(V1)", "I(V2)")
        yield "05_" + part, "\n".join(body), reader, (expect, expect), 1e-10
    shunt = "V1 a 0 1\nR1 a 0 1k Rpar=1k\nB2 mon 0 V=I(R1)*1k\nR2 mon 0 1k\n.op"
    yield "06_lead", shunt, op("I(V1)", "V(MON)"), (-.002, 2.), None

    for name, card in [("family", "dm"), ("exact", "dm.1")]:
        body = ("VD s 0 2 AC 1\nVG g 0 2\nRsrc s d 15 noiseless\n"
                f"M1 d g 0 0 {card} w=20u l=1u\n"
                ".model dm.1 nmos(level=14 vth0=1 lmin=.5u lmax=1.5u wmin=1u wmax=25u noiseless)\n"
                ".noise v(d) VD lin 2 1 1k")
        yield "07_" + name, body, col("onoise_spectrum"), (0.,), 1e-20
    for name, flag in [("numeric", "noiseless=1"), ("bare", "noiseless")]:
        body = ("V1 a 0 0 AC 1\nR1 a b 1k noiseless\n"
                f"C1 b 0 1n Rpar=1k {flag}\n.noise v(b) V1 lin 2 1 1k")
        yield "08_" + name, body, col("onoise_spectrum"), (0.,), 1e-20
    for name, flag in [("parameter", "{qflag}"), ("literal", "0")]:
        body = ("V1 a 0 0 AC 1\nR1 a b 1k noiseless\nX1 b 0 modc qflag=0\n"
                ".subckt modc b z params: qflag=1\n"
                f"C1 b z 1n Rpar=1k noisy={flag}\n.ends\n.noise v(b) V1 lin 2 1 1000")
        yield "08_" + name, body, col("onoise_spectrum"), (0.,), 1e-20

    for name, extra in [("open", ""), ("cap", "C1 b 0 1u\n")]:
        body = "V1 a 0 1\nR1 a b 1n\n" + extra + ".save V(a) V(b) I(V1) I(R1)\n.op"
        yield "09_" + name, body, op("I(V1)", "I(R1)"), (0., 0.), 1e-12
    for name, r in [("link", "1n"), ("short", "0")]:
        body = f"V1 a 0 1\nR1 a b {r}\nD1 0 b dm\n.model dm D(Is=1n)\n.options gmin=0\n.op"
        yield "09_diode_" + name, body, op("I(V1)"), (-1e-9,), 1e-11
    source = "I1 0 x DC 1u AC 1 M=4\nR1 x 0 1k\n"
    yield "10_ac", source + ".ac lin 1 1 1", col("Re(V(X))"), (4000.,), 1e-7
    yield "10_xf", source + ".tf V(x) lin 1 1 1", col("Re(V(X)/I1)"), (4000.,), 1e-7
    yield "11_overflow", "I1 0 out 0 M=1e308\nR1 out 0 1\n.dc I1 2 3 1", None, "reject", None
    yield "11_static", "I1 0 out 1e308 M=2\nR1 out 0 1\n.op", None, "reject", None
    for name, flag in [("reuse", ""), ("restart", " restart=yes")]:
        yield "12_missing_" + name, "R1 0 0 1\n.dc vmissing 1 3 1" + flag, None, "reject", None
    for name, options in [("default", ""), ("tight", ".options reltol=1e-6 trtol=1\n")]:
        body = ("C1 a 0 1n IC=1\nL1 a 0 1m IC=0\n" + options +
                ".tran 0 628.31853071796u UIC\n.save V(a) I(L1)")
        yield "13_tank_" + name, body, col("V(A)", -1), (1.,), None
    for name, attr in [("ambient", ""), ("instance", "TEMP=27")]:
        body = f"I1 0 x AC 1\nR1 x 0 1k {attr}\n.noise v(x) I1 lin 2 1 2"
        yield "14_temp_" + name, body, col("onoise_spectrum"), (math.sqrt(4 * 1.380649e-23 * 300.15 * 1e3),), None
    for name, extra in [("alone", ""), ("floating", "R2 n m 1k\n")]:
        body = "I1 0 a 1e-14\nR1 a 0 1e14\n" + extra + ".options abstol=1e-19 reltol=1e-7\n.op"
        yield "15_" + name, body, op("V(A)"), (1.,), 2e-5
    for name, extra in [("bare", ""), ("probe", "B1 out 0 V={1000*I(R1)}\n")]:
        body = "V1 a 0 1 AC 1\nR1 a b 1k AC=0\nR2 b 0 1k\n" + extra + ".ac lin 2 1 1k"
        yield "16_" + name, body, col("Re(V(B))"), (1.,), 1e-9


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("rspice", type=Path)
    args.add_argument("--keep", type=Path)
    options = args.parse_args()
    exe = options.rspice.resolve(strict=True)
    failed = False
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        if options.keep:
            folder = options.keep.resolve()
            folder.mkdir(parents=True, exist_ok=False)
        table = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
        table.writerow(("case", "status", "exit", "rows", "observed", "reference", "abs_tol"))
        for name, body, reader, expected, tol in cases():
            try:
                proc, rows, data = simulate(exe, folder, name, body)
                if expected == "reject":
                    obs = "rejected" if proc.returncode else str(rows[0])
                    status = "PASS" if 0 < proc.returncode < 124 and "Error:" in proc.stderr else "FAIL"
                elif proc.returncode:
                    obs, status = proc.stderr[-250:].strip().replace("\n", " "), "ERROR"
                else:
                    obs = reader(rows, data, proc.stdout)
                    if tol is None:
                        status = "REVIEW"
                    else:
                        match = len(obs) == len(expected) and all(abs(x-y) <= tol for x, y in zip(obs, expected))
                        status = "PASS" if match else "FAIL"
                table.writerow((name, status, proc.returncode, len(rows), obs, expected, tol))
            except Exception as exc:
                status = "ERROR"
                table.writerow((name, status, "", "", str(exc), expected, tol))
            failed |= status in ("ERROR", "FAIL")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
