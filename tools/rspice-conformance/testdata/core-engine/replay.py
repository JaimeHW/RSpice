"""Replay the core-engine audit with Python 3.10+ and a supplied RSpice CLI."""
import argparse
import csv
import hashlib
import json
import math
import re
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def require(ok, detail):
    if not ok:
        raise ValueError(detail)


def fixtures(work, checks):
    files = [part.split("\n", 1) for part in (HERE / "fixtures.txt").read_text().split("@@ ")[1:]]
    names = {name for name, _ in files}
    expected = {name for row in checks for name in row["fixtures"].split(",")}
    require(len(files) == len(names) == 86 and names == expected, "fixture inventory changed")
    for name, text in files:
        require(Path(name).name == name and text.strip(), name)
        (work / name).write_text(text, encoding="utf-8")


# Fixed grids need every row. Adaptive grids need the requested stop and
# the number of accepted points reported by the CLI.
GRIDS = {
    1: "ac1m ac1mb dcmop generic_ac rc_pz rc_tfv",
    2: "gshunt_ac gshunt_n par_topo quiet_noise swac vdtox gshunt_hb.pac-001 "
       "gshunt_pn.pnoise-001 gshunt_pss.pac-001 gshunt_qn.qpnoise-001 rc_pac.pac-001 "
       "silent_hb.pnoise-001 silent_pss.pnoise-001 silent_qpss.qpnoise-001 swpachb.pac-001 swpacpss.pac-001",
    3: "dacrefac dacrefdc dcm dctemp diode_ diode_temp=27 generic_dc half100 half1M lser "
       "lser_actual multi rc_ac rc_noise rc_pnoise.pnoise-001 rc_sens spp vdmos_both vdmos_instance",
    4: "d1 d2 dc2R dc2Rswap quasi swdrivehb gshunt_pn.hb-001 silent_hb.hb-001",
    5: "ind_dc quasird",
    6: "rc_hb rc_pnoise.hb-001",
    9: "rc_dc swdriveqpss silent_qpss.qpss-001 gshunt_qn.qpss-001",
    10: "mcrep meas_const.four-001 rc_four.four-001",
    11: "swpachb.hb-001",
    13: "gshunt_hb.hb-001",
    49: "qpair",
    301: "rc_ac_meas",
}
STOPS = {
    4e-9: "crossing dcase dnbainactive timer20 timerneg touch",
    6e-9: "charge",
    20e-9: "dacbias",
    1e-6: "xyce0 xyce1 xycep swdrivepss silent_pss.pss-001 swpacpss.pss-001 gshunt_pss.pss-001",
    5e-6: "meas_cap",
    1e-5: "pat",
    1e-3: "test1 test2 rc_pac.pss-001 prefix.tran-001",
    2e-3: "fft_dist.tran-001 resume.tran-001 legacy.tran-001 fft_zero.tran-001 meas_const.tran-001 meas_zeroonly",
    8e-3: "rc_four.tran-001",
}


def read_tables(work, key, log):
    tables = {}
    paths = sorted(work.glob(key + ".*csv"))
    if key in ("param_expr", "temp"):
        ordered = re.findall(r"Results exported to: (\S+\.csv)", log)
        require(len(set(ordered)) == len(paths) == (3 if key == "param_expr" else 2), ordered)
        paths = [work / name for name in ordered]
    for i, path in enumerate(paths):
        name = path.stem
        if key.startswith("vdmos_"):
            name = key
        if key in ("param_expr", "temp"):
            name = f"{key}.{i}"
        with path.open(encoding="utf-8-sig", newline="") as src:
            reader = csv.DictReader(s for s in src if not s.startswith("#"))
            rows = list(reader)
            require(rows and len(set(reader.fieldnames)) == len(reader.fieldnames)
                    and all(None not in r and None not in r.values() for r in rows), path.name)
        tables[name] = rows
    sizes = {k: n for n, keys in GRIDS.items() for k in keys.split() if k.split(".")[0] == key}
    if key in ("param_expr", "temp"):
        sizes = dict.fromkeys(tables, 3)
    for name, n in sizes.items():
        require(len(tables[name]) == n, f"{name}: expected {n} rows")
    for stop, keys in STOPS.items():
        for name in keys.split():
            if name.split(".")[0] == key:
                times = [float(row["time"]) for row in tables[name]]
                require(len(times) >= 2 and math.isclose(times[-1], stop)
                        and all(x <= y for x, y in zip(times, times[1:])), f"{name} time grid")
                if ".pss-" not in name and name != "swdrivepss":
                    require(f" {len(times)} time points computed" in log, f"{name} truncated")
    return tables


def run(exe, work):
    tables, logs, errors, reports, codes = {}, {}, {}, {}, {}
    jobs = [(p.stem, p, []) for p in sorted(work.glob("*.cir"))]
    jobs += [("prefix", Path("fft_dist.cir"), ["--checkpoint", "part.chk", "--tran-stop", "1m"]),
             ("resume", Path("fft_dist.cir"), ["--resume", "part.chk"]),
             ("legacy", Path("fft_dist.cir"), ["--resume", "legacy.chk"])]
    for key, deck, flags in jobs:
        if key.startswith("xyce"):
            flags = ["--spice-dialect", "xyce"]
        if key == "mcrep":
            flags = ["--monte-carlo", "10", "--seed", "37", "--mc-spread", ".1", "--mc-param", "x"]
        spectral = key in ("fft_dist", "prefix", "resume", "legacy", "meas_const", "meas_zeroonly", "fft_zero")
        if spectral:
            flags += ["--meas-file", key + ".json"]
        try:
            if key == "legacy":
                # Reproduce a pre-FFT-history checkpoint. Remove only the
                # optional v1 tail, preserving the same solver state and seam.
                prefix = (work / "part.chk").read_bytes()
                before, marker, _ = prefix.partition(b"\nfft_history 1 ")
                require(marker and before.startswith(b"RSPICE-CHECKPOINT "), "missing FFT history tail")
                (work / "legacy.chk").write_bytes(before + b"\n")
            args = [exe, "run", deck.name, "--no-store", "-f", "csv", "-o", key + ".csv", *flags]
            proc = subprocess.run(args, cwd=work, capture_output=True, timeout=45)
            logs[key] = (proc.stdout + proc.stderr).decode(errors="replace")
            codes[key] = proc.returncode
            require(proc.returncode == 0 or (spectral and proc.returncode == 3),
                    f"exit {proc.returncode} {logs[key].strip()[-180:]}")
            tables.update(read_tables(work, key, logs[key]))
            if spectral:
                reports[key] = json.loads((work / (key + ".json")).read_text(encoding="utf-8"))
        except subprocess.TimeoutExpired:
            errors[key] = "timeout"
        except (KeyError, ValueError, OSError, csv.Error) as err:
            errors[key] = str(err)
    return tables, logs, errors, reports, codes


def measure(log, name):
    value, = re.findall(rf"(?im)^\s*{name}\s*=\s*(\S+)", log)
    return float(value)


def unavailable(report, names, code, reason, log):
    rows = report["measurements"]
    require(code == 3 and report["failed"] == len(rows) == len(names)
            and {r["name"] for r in rows} == set(names), f"exit {code}, failed {report['failed']}")
    for r in rows:
        require(r["passed"] is False and r["value"] is None and r["raw_value"] is None
                and re.search(reason, r["error"] or "", re.I)
                and not re.search(rf"(?im)^\s*{r['name']}\s*=\s*[+\-.\d]|^\s*{r['name']}\s*=\s*(nan|inf)", log), r)
    return 1


def fft(rows, report, code, log, key):
    require(rows, "missing FFT output")
    row = rows[0]
    require(float(row["stop_time_s"]) == (0.001 if key == "prefix" else 0.002), "wrong FFT window")
    require(code == 0 and report["passed"] == 1 and report["failed"] == 0
            and len(rows) == 513 and all(r["status"] == "complete" and r["record_kind"] == "bin"
            and int(r["bin_index"]) == i and math.isfinite(float(r["magnitude"])) for i, r in enumerate(rows)),
            f"exit {code}, FFT {row['status']}, {len(rows)} rows")
    item, = report["measurements"]
    require(item["name"] == "THD1" and item["passed"] is True and item["error"] is None, item)
    return [measure(log, "THD1"), item["value"]]


def incomplete_fft(rows, report, code, log):
    require(len(rows) == 1, "expected one unavailable FFT record")
    row = rows[0]
    require(float(row["stop_time_s"]) == .002 and row["status"] == "incomplete-history"
            and row["record_kind"] == "unavailable" and not row["thd_db"], row["status"])
    unavailable(report, ["THD1"], code, r"incomplete[- ]history|missing samples", log)


def evaluate(checks, tables, logs, errors, reports, codes):
    results = {}

    def series(k, col):
        values = [float(row[col]) for row in tables[k]]
        require(all(math.isfinite(x) for x in values), f"{k} {col}: nonfinite")
        return values

    def v(k, col="V(OUT)", i=0):
        return series(k, col)[i]

    def ph(k, col="V(OUT)", i=0):
        return complex(v(k, f"Re({col})", i), v(k, f"Im({col})", i))

    def op(k, col="V(OUT)"):
        value, = [float(r["value"]) for r in tables[k] if r["signal"] == col]
        return value

    def check(number, actual, target):
        id_ = f"C{number:02}" if number > 0 else f"X{-number:02}"
        require(id_ not in results, f"duplicate {id_}")
        row = checks[id_]
        status = "FAIL"
        try:
            keys = [Path(f).stem for f in row["fixtures"].split(",") if f.endswith(".cir")]
            if id_ in ("X07", "C45"):
                keys = ["prefix", "resume", "legacy"] if id_ == "C45" else ["prefix"]
            for key in keys:
                if key in errors:
                    raise ValueError(f"{key}: {errors[key]}")
            a = actual()
            b = target() if callable(target) else target
            if id_ == "C45":
                incomplete_fft(tables["legacy.fft"], reports["legacy"], codes["legacy"], logs["legacy"])
            if not isinstance(a, list):
                a, b = [a], [b]
            rel, tol = (float(row[k]) if row[k] != "-" else 0 for k in ("rtol", "atol"))
            if number == -1:
                rel = 1e-5
            if number in (23, 24, 25, 26, 27):
                rel = tol = 0
            if len(a) == len(b) and a and all(
                math.isfinite(abs(x)) and math.isfinite(abs(y)) and abs(x-y) <= max(tol, rel*abs(y))
                for x, y in zip(a, b)
            ):
                status = "PASS"
            detail = f"{a} expected {b}"
        except (KeyError, TypeError, IndexError, ValueError, ArithmeticError) as err:
            detail = str(err)
        results[id_] = row | {"candidate": status, "evidence": " ".join(detail.split())}
        print(id_, status, row["assertion"], results[id_]["evidence"])

    check(1, lambda: v("pat", "time", -1), 1e-5)
    for i, k, axis, grid, values in (
        (2, "dc2R", "R1", [1000, 2000], [.5, 1/3, 1, 2/3]),
        (3, "dc2Rswap", "V1", [1, 2], [.5, 1, 1/3, 2/3]),
    ):
        check(i, lambda: series(k, axis) + series(k, "V(OUT)"), grid * 2 + values)
    check(4, lambda: series("dcm", "I1") + series("dcm", "V(A)") + [op("dcmop", "V(A)")],
          [0, .001, .002, 0, 4, 8, 8])
    check(5, lambda: sum((series("dctemp", c) for c in ("TEMP", "V(IN)", "V(OUT)")), []), [20, 30, 40]*3)
    # Check the two weak KCL balances in volts so a tiny current cannot
    # disappear beneath the absolute voltage tolerance.
    def divider(k, read, load):
        values = [read(k, c) for c in ("V(VIN)", "V(A)", "V(B)")]
        if read is op:
            require(len(tables[k]) == 5, f"{k}: V(A)={values[1]}, expected 5 rows")
        else:
            require("Re(I(R2))" in tables[k][0], f"{k}: V(A)={values[1]}, missing I(R2)")
        return values + [load * read(k, c) for c in ("I(V1)", "I(R2)")]

    for i, k in enumerate(("stiff", "stiffb"), 6):
        check(i, lambda: divider(k, op, 1e8), [12, 6, 6, -6, 6])
    for i, k in enumerate(("ac1m", "ac1mb"), 8):
        check(i, lambda: divider(k, ph, 1e12), [1, .5, .5, -.5, .5])
    for i, k in enumerate(("test1", "test2"), 10):
        check(i, lambda: v(k, "V(A)", -1), 3/math.e)
    for i, k in enumerate(("half100", "half1M"), 12):
        check(i, lambda: [v(k, "frequency", 1), ph(k, "V(B)", 1)], [5e8, -.5])
    check(14, lambda: [op("ind_dc", c) for c in ("V(OUT)", "I(V1)", "I(L1)")], [1/3, -1/15, 1/15])
    out = 1 / (1 + 10 * (1/(10 + 2j*math.pi) + .1 + 2j*math.pi))
    check(15, lambda: [ph("par_topo", c, 1) for c in ("V(OUT)", "I(L1)")], [out, (1-out)/10])
    check(16, lambda: [ph("lser", c, i) for i in range(3) for c in ("V(OUT)", "I(C1)")],
          lambda: [ph("lser_actual", c, i) for i in range(3) for c in ("V(OUT)", "I(L1)")])
    check(17, lambda: [ph("multi", c, i) for i in range(3) for c in ("V(OUT)", "I(C1)")],
          lambda: [x for i in range(3) for x in (ph("multi", "V(REF)", i),
                   ph("multi", "I(C2)", i) + ph("multi", "I(C3)", i))])
    check(18, lambda: abs(ph("vdtox", "I(V1)")), 2*math.pi*.001)
    check(19, lambda: v("vdmos_instance", "inoise_spectrum"), lambda: v("vdmos_both", "inoise_spectrum"))
    check(20, lambda: v("diode_temp=27", "onoise_spectrum"), lambda: v("diode_", "onoise_spectrum"))
    for i, ac, dc, span in ((21, "generic_ac", "generic_dc", .00002), (22, "dacrefac", "dacrefdc", 2)):
        check(i, lambda: ph(ac), lambda: (v(dc, i=-1) - v(dc)) / span)

    def yz(k):
        return [v(k, c, -1) for c in ("V(Y)", "V(Z)")]

    for i, k in enumerate(("timer20", "timerneg", "dcase"), 23):
        check(i, lambda: yz(k), [1, 1])
    check(26, lambda: yz("touch"), [-1, 0])
    check(27, lambda: yz("crossing"), [2, 1])
    check(28, lambda: yz("charge"), [.01, .01])
    check(29, lambda: [f(series("dacbias", c)) for f in (min, max) for c in ("V(OUT1)", "V(OUT2)")], [.5]*4)
    check(30, lambda: max(series("swdrivepss", "I(S1)")), .05)
    for i, k in enumerate(("swdrivehb", "swdriveqpss"), 31):
        check(i, lambda: ph(k, i=series(k, "frequency").index(0.0)), .95)
    check(33, lambda: v("quiet_noise", "onoise_spectrum"), 0)
    for i, k in enumerate(("silent_hb", "silent_pss"), 34):
        check(i, lambda: v(k+".pnoise-001", "output_noise"), 0)
    check(36, lambda: v("silent_qpss.qpnoise-001", "output(1).noise_psd"), 0)
    for i, k in enumerate(("swpachb", "swpacpss", "gshunt_hb", "gshunt_pss"), 37):
        check(i, lambda: ph(k+".pac-001", "V(OUT):sb0"), lambda: ph("swac" if i < 39 else "gshunt_ac"))
    for i, k, col in ((41, "gshunt_pn.pnoise-001", "output_noise"), (42, "gshunt_qn.qpnoise-001", "output(1).noise_psd")):
        check(i, lambda: v(k, col), lambda: v("gshunt_n", "onoise_spectrum")**2)
    check(43, lambda: measure(logs["meas_cap"], "CHARGE"), 1e-9)
    for i, k in ((44, "fft_dist"), (45, "resume"), (-7, "prefix")):
        check(i, lambda: fft(tables[k+".fft"], reports[k], codes[k], logs[k], k), [-20, -20])
    xyce = ("xyce0", "xyce1", "xycep")
    for i, k in enumerate(xyce, 46):
        check(i, lambda: v(k, i=-1), 1/.9)

    def rc(f):
        return 1 / (1 + 2j*math.pi*f*.001)

    thermal = 4*1.380649e-23*300.15*1000
    check(49, lambda: ph("rc_ac", i=-1), rc(1000))
    check(50, lambda: measure(logs["rc_ac_meas"], "CUT"), 1000/(2*math.pi))
    check(51, lambda: [measure(logs["rc_dc"], n) for n in ("DELTA", "AVG", "AREA")], [1, .5, -.3])
    check(52, lambda: [v("rc_tfv", n) for n in ("transfer_function", "output_impedance_at_v(out)")], [1, 1000])
    check(53, lambda: v("rc_pz", "Re(pole(1))"), -1000)
    check(54, lambda: ph("rc_sens", "dV(OUT)/d(R1)", -1), -2j*math.pi*.001*rc(1000)**2)
    check(55, lambda: v("rc_noise", "onoise_spectrum"), math.sqrt(thermal)*abs(rc(10)))
    check(56, lambda: [ph("spp", n) for n in ("S_1_1", "S_2_1")], [.5, .5])
    check(57, lambda: v("d1", "magnitude(2f1:V(OUT))"), .5)
    check(58, lambda: v("d2", "magnitude(3f1:V(OUT))"), .25)
    check(59, lambda: v("rc_four.four-001", "magnitude", 1), abs(rc(1000)))
    check(60, lambda: ph("rc_hb", i=1), -1j*rc(1000))
    check(61, lambda: v("rc_pac.pss-001"), 1+rc(1000).imag)
    check(62, lambda: ph("rc_pac.pac-001", "V(OUT):sb0"), rc(10))
    check(63, lambda: v("rc_pnoise.pnoise-001", "output_noise"), thermal*abs(rc(10))**2)
    check(64, lambda: [ph("qpair", i=i) for i, x in enumerate(series("qpair", "Im(V(IN))")) if x < -.01],
          [-.25j*rc(1414.21356237), -.5j*rc(1000)])
    for i, k, expected in ((65, "param_expr", [1/3, 1/5, 1/7]), (66, "temp", [.5, 1/3])):
        check(i, lambda: [op(f"{k}.{j}") for j in range(len(expected))], expected)
    check(67, lambda: series("mcrep", "trial_index") + series("mcrep", "V(OUT)"), list(range(10)) + [2/3]*10)

    # ngspice 46 inserts its RQ/VQ drain branch only for RD > 0.
    check(-1, lambda: [op(k, "I(V1)") for k in ("quasi", "quasird")], [-2.5, -.7426573862])
    # IEEE 1800-2017 4.6 and 10.4.2 preserve execution order for NBAs
    # in one process updating in one time slot. Check both statement
    # orders and the event itself. Icarus 13 gives the timed write
    # priority in both orders, which hides a lost event on Y.
    check(-2, lambda: [v("dnbainactive", f"V({name})", -1)
                       for name in ("Y", "Z", "REV", "SEEN")], [0, 0, 1, 1])
    for i, k, names in ((-3, "meas_const", ["DIST"]), (-4, "meas_zeroonly", ["DIST"]),
                        (-5, "fft_zero", ["SNDR1", "ENOB1", "THD1", "SFDR1", "SNR1"])):
        check(i, lambda: unavailable(reports[k], names, codes[k], "fundamental", logs[k]), 1)
    check(-6, lambda: [v("meas_const.four-001", "dc_component"),
                       tables["meas_const.four-001"][1]["thd_percent"].lower() in ("undefined", "unavailable")],
          [1, True])

    def nox():
        counts = [len(tables[k]) for k in xyce]
        for k in xyce:
            require(all(math.isclose(y, t*1e6/.9, rel_tol=.001, abs_tol=1e-10)
                        for y, t in zip(series(k, "V(OUT)"), series(k, "time"))), k)
        require(max(counts) <= 2*min(counts), f"accepted point counts {counts}")
        return 1

    check(-8, nox, 1)
    require(results.keys() == checks.keys(), "incomplete checklist")
    return [results[k] for k in checks]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--revision", help="candidate SHA, defaults to embedded commit")
    parser.add_argument("--report", type=Path, help="write checklist TSV and adjacent JSON manifest")
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    with (HERE / "checks.tsv").open(encoding="utf-8", newline="") as f:
        rows = list(csv.DictReader(f, delimiter="\t"))
    checks = {r["check_id"]: r for r in rows}
    require(len(checks) == len(rows) == 75, "checklist inventory changed")
    with tempfile.TemporaryDirectory(prefix="rspice-engine-") as tmp:
        work = Path(tmp)
        fixtures(work, rows)
        data = run(exe, work)
        results = evaluate(checks, *data)
    tool = data[3].get("fft_dist", {}).get("tool", {})
    manifest = {"revision": args.revision or tool.get("commit"), "tool": tool,
                "sha256": hashlib.sha256(exe.read_bytes()).hexdigest()}
    print(json.dumps(manifest))
    if args.report:
        with args.report.open("w", encoding="utf-8", newline="") as f:
            writer = csv.DictWriter(f, fieldnames=list(rows[0]), delimiter="\t")
            writer.writeheader()
            writer.writerows(results)
        args.report.with_suffix(".json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    for group in ("C", "X"):
        selected = [r for r in results if r["check_id"].startswith(group)]
        passed = sum(r["candidate"] == "PASS" for r in selected)
        print(f"{group}: {passed} passed, {len(selected) - passed} failed of {len(selected)} checks")
    return any(r["candidate"] != "PASS" for r in results)


if __name__ == "__main__":
    raise SystemExit(main())
