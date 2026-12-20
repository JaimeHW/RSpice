"""Replay the R01-R52 circuits and the six additional digital delay grids.

Run with Python 3.10+ and a Verilog-AMS enabled rspice executable. --out
retains one isolated run directory per circuit plus the assertion-level
results.json. All failures, including unexecuted checks, are fatal.
"""
import argparse
import csv
import hashlib
import json
import math
import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
STEPS_PS = (500, 37, 20, 13, 10, 5)
THERMAL = math.sqrt(4 * 1.380649e-23 * 300.15 * 1000)
DELAYED = -1e6 * math.expm1(-1e-11 / 1e-3) * math.exp(-2.99e-9 / 1e-3)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def inputs(root=ROOT):
    with (root / "cases.tsv").open(encoding="ascii", newline="") as f:
        cases = list(csv.DictReader(f, delimiter="\t"))
    require([c["case"] for c in cases] == [f"R{i:02}" for i in range(1, 53)],
            "expected each case R01-R52 once in order")
    decks = {c["deck"] for c in cases}
    require(len(decks) == 52, "duplicate deck")
    hdl = {c["deck"][:-4] + ".vams" for c in cases if c["item"].startswith("F3")}
    files = {}
    for entry in (root / "fixtures.txt").read_text(encoding="ascii").split("@@ ")[1:]:
        name, source = entry.split("\n", 1)
        require(re.fullmatch(r"[\w-]+\.(cir|vams)", name) and name not in files and source.strip(),
                f"invalid or duplicate fixture {name}")
        files[name] = source
    require(len(hdl) == 16 and set(files) == decks | hdl, "missing or unexpected fixture")
    for name in hdl:
        require(f'.va "{name}"' in files[name[:-5] + ".cir"], f"unbound HDL {name}")
    return cases, files


def finite(value):
    require(not isinstance(value, bool) and math.isfinite(float(value)), f"nonfinite value {value}")
    return float(value)


def table(path, analysis, grid=None, *, input_noise="voltage"):
    """Check every exported field, including unselected rows and typed CSV metadata."""
    with path.open(encoding="utf-8-sig", newline="") as stream:
        header, *rows = csv.reader(stream, strict=True)
    require(len(set(header)) == len(header), "duplicate CSV header")
    if analysis == "op":
        require(header == ["signal", "value"] and rows, "invalid OP table")
        values = {name: finite(value) for name, value in rows}
        require(len(values) == len(rows), "duplicate OP signal")
        return values
    meta = rows.pop()
    require(meta[0] == "# RSpiceTableLayoutV2", "missing layout")
    layout = json.loads(meta[1])
    require(layout["analysis"] == analysis and [col["name"] for col in layout["columns"]] == header,
            "wrong analysis or column layout")
    for col in layout["columns"]:
        name = col["name"]
        raw = name.removeprefix("Re(").removeprefix("Im(")
        expected = {
            "time": ("time", None), "frequency": ("frequency", "Hz" if analysis in ("tf", "sens_ac") else None),
            "point": ("index", "1" if analysis == "tf" else None),
            "output_value": ("current", "A"), "transfer_function": ("conductance", "S"),
            "onoise_spectrum": ("voltage", "V/sqrt(Hz)"),
            "inoise_spectrum": (input_noise, "V/sqrt(Hz)" if input_noise == "voltage" else "A/sqrt(Hz)"),
        }.get(name)
        if raw.startswith("I(L1)/"):
            expected = ("gain", "S")
        elif raw.startswith(("I(", "Nominal output")):
            expected = ("current", "A")
        elif raw.startswith("V("):
            expected = ("voltage", "V")
        elif raw.startswith(("dI(", "d|I(", "darg(", "nominal(")):
            expected = ("parameter", None)
        elif raw.startswith(("sens:", "normalized(")):
            expected = ("dimensionless", "1")
        elif "impedance" in name:
            expected = ("resistance", "ohm")
        require((col["quantity"], col["unit"]) == expected, f"wrong unit or quantity for {name}")
        kind = "complex_real" if name.startswith("Re(") else "complex_imag" if name.startswith("Im(") else "real"
        require(col["kind"] == kind, f"wrong column kind for {name}")
    require(rows and all(len(row) == len(header) for row in rows), "missing or incomplete row")
    data = {key: list(map(finite, values)) for key, values in zip(header, zip(*rows))}
    if grid is None:
        t = data["time"]
        timings = json.loads((path.parent / "timings.json").read_text(encoding="utf-8"))
        require(timings["transient"]["accepted_steps"] + 1 == len(t), "missing transient row")
        require(t[0] == 0 and len(t) > 1 and all(a < b for a, b in zip(t, t[1:])),
                "invalid transient time axis")
    else:
        axis = "point" if grid == [0] else "frequency"
        require(data[axis] == grid, f"wrong {axis} coordinates")
    return data


def measurements(summary, key):
    require(summary["passed"] is True and len(summary["runs"]) == 1, "failed or missing run")
    run = summary["runs"][0]
    require(run["passed"] is True and run["analyses"] and all(
        a["status"] == "completed" and not a["nonfinite"] for a in run["analyses"]
    ), "incomplete analysis")
    wanted = {}
    if key.startswith("rc_"):
        wanted = {"FIRST": "V", "CHARGE": "C", "DIS": "C", "POWER": "J"}
    elif key.startswith("pulse"):
        wanted = {"SRC": "C", "INCR": "C", "MAXV": "V", "CHECK": "A"}
    rows = run["measurements"]
    require(len(rows) == len(wanted) and {m["name"] for m in rows} == wanted.keys(),
            "missing, duplicate or unexpected measurement")
    for m in rows:
        name = m["name"]
        require(m["passed"] is True and m["error"] is None, f"failed measurement {name}")
        # Derived expressions currently carry no explicit unit in the summary.
        require(m["unit"] == wanted[name] or (m["unit"] is None and wanted[name] != "V"),
                f"wrong measurement unit for {name}")
    return {m["name"]: finite(m["value"]) for m in rows}


# Expectations independent of the execution loop. A missing, added or
# duplicated assertion cannot silently lower the gate.
CHECKS = {
    "rc": "stop initial first_step FIRST CHARGE DIS POWER",
    "pulse": "stop kcl CHECK source resistor peak rise fall",
    "delay": "stop peak voltage",
    "grid": "stop peak voltage transitions rise fall charge",
    "weak": "source load",
    "divider": "a b",
    "closed": "a b source",
    "pair": "op ac",
    "noise": "asd_1 asd_2",
    "sens": "nominal derivative",
    "sens_ac": "magnitude nominal_1 derivative_1 nominal_2 derivative_2",
    "swept": "transfer_1 transfer_2 sources",
    "tf": "gain",
    "ac": "gain_1 gain_2",
    "tank": "start a x current stop",
    "rhs": "voltage",
}
EXTRA = {"rc": {"DIS"}, "pulse": {"CHECK", "resistor", "peak", "rise", "fall"}, "closed": {"source"},
         "swept": {"transfer_1", "sources"},
         "sens_ac": {"nominal_1", "derivative_1", "nominal_2", "derivative_2"}}


def evaluate(key, work, summary, *, grid=False):
    checks = {}
    m = measurements(summary, key)
    out = work / "out.csv"

    def check(label, actual, expected, rel=1e-5, tol=1e-14):
        require(label not in checks and math.isfinite(abs(actual)), f"invalid {label}")
        checks[label] = dict(actual=str(actual), expected=str(expected), rtol=rel, atol=tol,
                             ok=abs(actual - expected) <= max(tol, rel * abs(expected)))

    def phasor(name, i=0):
        return complex(d[f"Re({name})"][i], d[f"Im({name})"][i])

    if key.startswith("rc_"):
        group = "rc"
        d = table(out, "transient")
        check("stop", d["time"][-1], .001, 1e-12, 1e-21)
        check("initial", d["V(A)"][0], 1)
        check("first_step", d["V(A)"][1], math.exp(-d["time"][1] / 1e-9), .02, 1e-6)
        for name, expected in (("FIRST", math.exp(-1)), ("CHARGE", 1e-12),
                               ("DIS", -1e-12), ("POWER", .5e-12)):
            check(name, m[name], expected, .02, 1e-20)
    elif key in ("pulseR", "pulseV"):
        group = "pulse"
        d = table(out, "transient")
        branch, sign = ("I(I1)", 1) if key == "pulseR" else ("I(V1)", -1)
        check("stop", d["time"][-1], 1e-8, 1e-12, 1e-21)
        check("kcl", max(abs(sign*a-b) for a, b in zip(d[branch], d["I(R1)"])), 0, tol=1e-10)
        check("CHECK", m["CHECK"], 0, tol=1e-10)
        check("source", m["SRC"], sign * 1e-15, .05, 1e-20)
        check("resistor", m["INCR"], 1e-15, .05, 1e-20)
        check("peak", m["MAXV"], 1)
        for edge, target in (("rise", 1e-9), ("fall", 1.001e-9)):
            check(edge, min(abs(t-target) for t in d["time"]), 0, tol=1e-18)
    elif key.startswith(("extra_cascade", "stored_digital", "bounded_", "mixed_", "single_",
                         "asymmetric_", "timer_", "directarrive", "eventarrive")):
        group = "grid" if grid else "delay"
        d = table(out, "transient")
        check("stop", d["time"][-1], 6e-9, 1e-12, 1e-21)
        check("peak", max(d["V(Z)"]), 1)
        y = d["V(Y)"][-1]
        check("voltage", y, DELAYED if grid else .01, .05)
        if grid:
            # C dV/dt + V/R is the current injected by the delayed register.
            high = [c + r > 5e-4 for c, r in zip(d["I(CY)"], d["I(RY)"])]
            transitions = [(a, b) for a, b, on, after in
                           zip(d["time"], d["time"][1:], high, high[1:]) if on != after]
            check("transitions", len(transitions), 2)
            for index, (edge, target) in enumerate((("rise", 3e-9), ("fall", 3.01e-9))):
                # Either one-sided convention can put the change on this row.
                times = transitions[index] if index < len(transitions) else (0.,)
                check(edge, min(abs(t-target) for t in times), 0, tol=1e-18)
            leak = sum((b-a)*(r+s)/2 for a, b, r, s in
                       zip(d["time"], d["time"][1:], d["I(RY)"], d["I(RY)"][1:]))
            check("charge", 1e-12 * (y-d["V(Y)"][0]) + leak, 1e-14, .05, 1e-20)
    elif key in ("resistor", "switch"):
        group = "pair"
        op = table(work / "out.op-001.csv", "op")
        d = table(work / "out.ac-001.csv", "ac", [1000])
        check("op", op["V(B)"], 6)
        check("ac", phasor("V(B)"), .5)
    elif key.startswith("cond"):
        group = "weak"
        d = table(out, "op")
        check("source", d["I(V1)"], -1e-9, tol=1e-12)
        check("load", d["I(R2)"], 1e-9, tol=1e-12)
    elif key in ("off", "off-ref", "weakOn", "sw1u_10g", "sw1u_10g_control"):
        group = "closed" if key.startswith("sw1u") else "divider"
        d = table(out, "op")
        check("a", d["V(A)"], 6)
        check("b", d["V(B)"], 6)
        if group == "closed":
            check("source", d["I(V1)"], -6e-10, tol=1e-12)
    elif key.startswith(("bccnoise", "behavioral-noise")):
        group = "noise"
        d = table(out, "noise", [1, 2], input_noise="current" if key.startswith("behavioral") else "voltage")
        require(list(d) == ["frequency", "onoise_spectrum", "inoise_spectrum"], "invalid noise columns")
        for i, value in enumerate(d["onoise_spectrum"], 1):
            check(f"asd_{i}", value, 0 if key.endswith("-kcl") else THERMAL, 1e-4, 1e-16)
    elif key.startswith("behavioral-ac"):
        group = "ac"
        d = table(out, "ac", [1, 2])
        for i in range(2):
            check(f"gain_{i+1}", phasor("V(OUT)", i), 100)
    elif key.startswith("lead-tf"):
        group = "tf"
        check("gain", table(out, "tf", [0])["transfer_function"][0], 1/15)
    elif key.startswith(("lead-sensac", "lead-swept")):
        group = "swept" if key.startswith("lead-swept") else "sens_ac"
        d = table(out, "tf" if group == "swept" else "sens_ac", [1, 1e6])
        for i, frequency in enumerate(d["frequency"]):
            z = 10 + 2j * math.pi * frequency * .001
            y = 1 / (10 + 10*z / (10+z))
            if group == "swept":
                check(f"transfer_{i+1}", phasor("I(L1)/V1", i), y)
            else:
                check(f"nominal_{i+1}", phasor("Nominal output", i), y)
                check(f"derivative_{i+1}", phasor("dI(L1)/d(R1)", i), -y*y)
                if i == 1:
                    check("magnitude", d["d|I(L1)|/d(R1)"][i], -abs(y)*y.real)
        if group == "swept":
            check("sources", len(d), 3)  # one axis and one complex source
    elif key.startswith("lead-sens"):
        group = "sens"
        d = table(out, "sens", [0])
        check("nominal", d["output_value"][0], 1/15)
        check("derivative", d["dI(L1)/d(R1)"][0], -1/225)
    elif key.startswith("tank"):
        group = "tank"
        d = table(out, "transient")
        check("start", d["time"][0], 0, tol=1e-18)
        check("a", d["V(A)"][0], -1)
        check("x", d["V(X)"][0], -1)
        check("current", d["I(L1)"][0], .001)
        check("stop", d["time"][-1], 20e-9, 1e-12, 1e-21)
    elif key.startswith("rhs-order"):
        group = "rhs"
        check("voltage", table(out, "op")["V(OUT)"], .5)
    else:
        raise ValueError(f"no checks for {key}")
    require(checks.keys() == set(CHECKS[group].split()), f"assertion coverage for {key}")
    for name, result in checks.items():
        result["additional"] = grid or name in EXTRA.get(group, ())
    return checks


def run(exe, root, files, case, step=None):
    name = case["deck"]
    work = root / case["case"]
    work.mkdir()
    text = files[name]
    if step:
        require(text.count("6n 0 500p") == 1, "expected TMAX on stored_digital500p")
        text = text.replace("6n 0 500p", f"6n 0 {step}p")
    (work / name).write_text(text, encoding="ascii")
    hdl = Path(name).with_suffix(".vams").name
    if hdl in files:
        (work / hdl).write_text(files[hdl], encoding="ascii")
    args = ["run", name, "--isolated", "--no-store", "-f", "csv", "-o", "out.csv",
            "--summary", "summary.json", "--timings", "timings.json"]
    case["args"] = args
    with (work / "console.txt").open("wb") as log:
        process = subprocess.run([exe, *args], cwd=work, timeout=60, stdout=log,
                                 stderr=subprocess.STDOUT)
    case["exit"] = process.returncode
    if process.returncode:
        message = (work / "console.txt").read_text(encoding="utf-8", errors="replace").strip()
        raise ValueError(f"exit {process.returncode} {message[-500:]}")
    summary = json.loads((work / "summary.json").read_text(encoding="utf-8"))
    record, = summary["runs"]
    commands = re.findall(r"(?im)^\.(ac|op|tran|sens|tf|noise)\b", text)
    require([a["kind"] for a in record["analyses"]] == [c.lower() for c in commands],
            "missing, duplicate or unexpected analysis")
    case["backends"] = record["backends"]
    case["checks"] = evaluate(Path(name).stem, work, summary, grid=step is not None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--out", type=Path, help="new artifact directory")
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    out = args.out or Path(tempfile.mkdtemp(prefix="rspice-core-"))
    if args.out:
        out.mkdir(parents=True, exist_ok=False)
    cases, files = inputs()
    version = subprocess.check_output([exe, "--version"], text=True, timeout=30).strip()
    digest = hashlib.sha256()
    with exe.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    print(version, "Results in", out)
    grid = [dict(case=f"D{step}", item="F3a", deck="stored_digital500p.cir", tmax_ps=step)
            for step in STEPS_PS]
    for case in cases + grid:
        try:
            run(exe, out, files, case, case.get("tmax_ps"))
            misses = {name: check for name, check in case["checks"].items() if not check["ok"]}
            case["status"] = "FAIL" if misses else "PASS"
            if "tmax_ps" not in case:
                case["baseline"] = "FAIL" if any(not c["additional"] for c in misses.values()) else "PASS"
            details = ", ".join(f"{n}={c['actual']} expected {c['expected']}" for n, c in misses.items())
        except (OSError, subprocess.SubprocessError, KeyError, ValueError, TypeError, IndexError, csv.Error) as exc:
            case["status"] = "ERROR"
            if "tmax_ps" not in case:
                case["baseline"] = "ERROR"
            details = case["error"] = str(exc)
        print(case["case"], case["status"], case["deck"], details)
    totals = {status: sum(c["baseline"] == status for c in cases) for status in ("PASS", "FAIL", "ERROR")}
    failures = sum(c["status"] != "PASS" for c in cases + grid)
    print("Original cases", totals, "Failures including extra checks and grids", failures)
    report = dict(version=version, sha256=digest.hexdigest(), original=totals, cases=cases, grids=grid)
    (out / "results.json").write_text(json.dumps(report, indent=2, allow_nan=False), encoding="utf-8")
    return int(failures != 0)


if __name__ == "__main__":
    raise SystemExit(main())
