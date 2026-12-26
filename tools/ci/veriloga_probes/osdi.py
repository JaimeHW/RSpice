"""Compare terminal I-V and complex incremental admittance against OpenVAF/OSDI."""

import argparse
import csv
import math
from pathlib import Path
import shutil
import subprocess
import tempfile

# OpenVAF integration_tests relative path, module, extra grounded pins.
# The first two pins are drain/gate (collector/base). Diodes have one drive.
ROOT = Path(__file__).resolve().parents[3]
MODELS = {
    "DIODE/diode.va": ("diode_va", 2),
    "DIODE_CMC/diode_cmc.va": ("DIODE_CMC", 1),
    "EKV/ekv.va": ("ekv_va", 2),
    "BSIM3/bsim3.va": ("bsim3_va", 2),
    "BSIM4/bsim4.va": ("bsim4va", 2),
    "BSIMCMG/bsimcmg.va": ("bsimcmg_va", 3),
    "BSIMBULK/bsimbulk.va": ("bsimbulk", 3),
    "PSP103/psp103.va": ("PSP103VA", 2),
    "HiSIM2/hisim2.va": ("hisim2_va", 2),
    "ASMHEMT/asmhemt.va": ("asmhemt", 3),
    "HICUML2/hicuml2.va": ("hicumL2va", 3),
    "vbic_1.3/vacode/vbic_1p3.va": ("vbic13_4t", 2),
}


def execute(command, cwd):
    result = subprocess.run(command, cwd=cwd, text=True, errors="replace",
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=180)
    if result.returncode:
        raise ValueError((result.stderr or result.stdout)[-800:])
    return result


def measure(args, source, directory, module, grounds, temp, drive):
    diode = module.lower().startswith("diode")
    bipolar = module in ("hicumL2va", "vbic13_4t")
    noise = drive == "noise"
    # Explicit finite contact resistances prevent the default OSDI VBIC
    # initialization from yielding NaN branch currents in ngspice.
    params = " gmin=1e-12 rcx=1 rci=1 rbx=1 rbi=1 re=1 rs=1 rbp=1" if module == "vbic13_4t" else ""
    probes = ["VD"] if diode else ["VD", "VG"]
    nodes = ("d" if diode else "d g") + " 0" * grounds
    bias = [0.49] if diode else [1.2, 0.7 if bipolar else 0.9]
    # The roundoff in a 1 V difference across a 1 ohm contact alone can
    # exceed 1e-20 A. Keep the Newton tolerance well below the independent
    # current comparison threshold without forcing a transient solution.
    abstol = "1e-15" if module == "vbic13_4t" else "1e-20"
    top = f"* {module}\n.options temp={temp} tnom=27 gmin=1e-12 reltol=1e-9 abstol={abstol} vntol=1e-12\n"
    for name, voltage in zip(probes, bias):
        node = "supply" if noise and name == "VD" else name[1]
        excited = name == ("VG" if noise else drive)
        top += f"{name} {node} 0 {voltage} AC {int(excited)}\n"
    if noise:
        top += "RL supply d 100\n"
        analysis = "noise V(d) VG dec 1 1e3 1e6"
        samples = 4
    elif drive:
        analysis = "ac dec 1 1e3 1e6"
        samples = 4
    else:
        stop = 0.56 if diode else (0.8 if bipolar else 1.2)
        analysis = f"dc {probes[-1]} 0 {stop} {stop / 8:g}"
        samples = 9
    signals = ["onoise_spectrum", "inoise_spectrum"] if noise else [f"I({name})" for name in probes]
    outputs = " ".join(signals)
    ref = directory / "reference.dat"
    ref.unlink(missing_ok=True)
    (directory / "reference.sp").write_text(
        top + ".control\npre_osdi model.osdi\n" + analysis
        + ("\nsetplot noise1" if noise else "")
        + f"\nset numdgt=16\nwrdata {ref.name} {outputs.lower()}\nquit\n.endc\n"
        + f"N1 {nodes} cmp\n.model cmp {module}{params}\n.end\n", encoding="utf-8")
    ng = execute([args.ngspice, "-n", "-b", "reference.sp"], directory)
    if "transient op started" in (ng.stderr + ng.stdout).lower():
        raise ValueError("ngspice fell back to a transient operating point")
    if not ref.is_file():
        raise ValueError(f"OSDI produced no measurements: {(ng.stderr + ng.stdout)[-600:]}")
    reference = [[float(v) for v in line.split()] for line in ref.read_text().splitlines()]
    (directory / "check.cir").write_text(
        top + f'.va "{source.as_posix()}" {module} module={module}\n'
        + f"X1 {nodes} {module}{params}\n" + ("" if noise else f".save {outputs}\n")
        + f".{analysis}\n.end\n", encoding="utf-8")
    res = execute([args.rspice, "--isolated", "run", "check.cir", "--no-store",
                   "-f", "csv", "-o", "-", "-q"], directory)
    data = list(csv.reader(res.stdout.splitlines()))
    complex_ac = drive and not noise
    labels = [f"{part}({s})" for s in signals for part in ("Re", "Im")] if complex_ac else signals
    header = next((i for i, row in enumerate(data) if set(labels) <= set(row)), None)
    if header is None:
        raise ValueError(f"missing {labels} in {res.stdout[:200]}")
    cols = [data[header].index(label) for label in labels]
    rows = [r for r in data[header+1:] if r and not r[0].startswith("#")]
    if len(rows) != samples or len(reference) != samples:
        raise ValueError(f"expected {samples} points, found {len(rows)} and {len(reference)}")
    for row, oracle in zip(rows, reference, strict=True):
        x = float(row[0])
        if not math.isclose(x, oracle[0], rel_tol=1e-10, abs_tol=1e-14):
            raise ValueError(f"sweep mismatch {x} vs {oracle[0]}")
        values = [v for i, v in enumerate(oracle) if i % (3 if complex_ac else 2)]
        for label, col, expected in zip(labels, cols, values, strict=True):
            actual = float(row[col])
            # Convert imaginary admittance to incremental capacitance.
            if noise:
                atol, units = 1e-16, "V/sqrt(Hz)"
            elif label.startswith("Im"):
                actual /= math.tau * x
                expected /= math.tau * x
                atol, units = 1e-19, "F"
            else:
                atol, units = (1e-11, "S") if drive else (1e-12, "A")
            if not (math.isfinite(actual) and math.isfinite(expected)
                    and math.isclose(actual, expected, abs_tol=atol, rel_tol=5e-5)):
                raise ValueError(f"{label} at {x:g}: {actual:.10g} vs {expected:.10g} {units}")
    return samples * len(cols)


def prepare_input(source, module, directory):
    """Generate equivalent comparison inputs without touching either source tree."""
    if module not in ("bsim4va", "hisim2_va"):
        return source
    copy = directory / "model" / source.name
    shutil.copytree(source.parent, copy.parent)
    text = copy.read_bytes()
    if module == "bsim4va":
        # Give the parallel noise currents their own branches. In the original
        # they replace the shorts in RSpice and leave them intact in OpenVAF-R.
        replacements = [
            (b"electrical d, g, s, b,di, si,gi, gm,bi,sbulk,dbulk;",
             b"electrical d, g, s, b,di, si,gi, gm,bi,sbulk,dbulk;\n"
             b"    branch(di,d) rd_noise; branch(si,s) rs_noise;"),
            (b"I(di, d) <+ white_noise", b"I(rd_noise) <+ white_noise"),
            (b"I(si, s) <+ white_noise", b"I(rs_noise) <+ white_noise"),
        ]
    else:
        # Equivalent grouping of a term dropped in OpenVAF-R's full HiSIM2
        # model. Both compilers always receive the same source.
        replacements = [(b"Vgp + beta_inv - 0.5e0 * ( 2.0e0 * Ps0 + Pds )",
                         b"(Vgp - Ps0) + (beta_inv - 0.5e0 * Pds)")]
    for old, new in replacements:
        if text.count(old) != 1:
            raise ValueError(f"unexpected {module} source, check revision")
        text = text.replace(old, new)
    copy.write_bytes(text)
    print(f"{module}: comparing adapted source", flush=True)
    return copy


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("rspice", "openvaf", "ngspice", "integration-tests"):
        parser.add_argument("--" + name, type=lambda p: Path(p).resolve(strict=True), required=True)
    parser.add_argument("--module", action="append", choices=[m for m, _ in MODELS.values()])
    parser.add_argument("--temp", type=float, action="append", help="degrees Celsius, repeatable")
    parser.add_argument("--adapt", action="store_true", help="use explicit BSIM4 noise branches and regroup one HiSIM2 expression")
    args = parser.parse_args()
    failures = checks = 0
    for path, (module, grounds) in MODELS.items():
        if args.module and module not in args.module:
            continue
        base = ROOT / "models/veriloga" if module == "vbic13_4t" else args.integration_tests
        source = base / path
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            try:
                if args.adapt:
                    source = prepare_input(source, module, directory)
                execute([args.openvaf, "-o", directory / "model.osdi", source], source.parent)
            except (OSError, ValueError, subprocess.TimeoutExpired) as error:
                failures += 1
                print(f"FAIL {module} compilation: {error}", flush=True)
                continue
            drives = [None, "VD"] if module.lower().startswith("diode") else [None, "VD", "VG"]
            if module == "hicumL2va":
                drives.append("noise")
            for temp in args.temp or [27]:
                for drive in drives:
                    name = f"{module} {temp:g} C {drive or 'DC'}"
                    try:
                        n = measure(args, source, directory, module, grounds, temp, drive)
                        checks += n
                        print(f"PASS {name} ({n} values)", flush=True)
                    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
                        failures += 1
                        print(f"FAIL {name}: {error}", flush=True)
    print(f"{checks} values matched in successful runs, {failures} failed runs")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
