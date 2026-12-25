"""Switched-capacitor qualification using C11 with Verilog and PULSE clocks.

The capacitor ratio fixes the discrete-time pole. The finite switch settling
time is far shorter than the on interval. Check the held fundamental with
the sampling delay and the sampled kT/C noise after charge sharing.
"""
import argparse
import cmath
import csv
import json
import math
from pathlib import Path
import shutil
import subprocess
import tempfile


def run(exe, folder, driver, kind):
    stem = driver + "." + kind
    proc = subprocess.run([exe, "--isolated", "run", stem+".cir", "-o", stem+".csv", "-f", "csv"],
                          cwd=folder, timeout=120, text=True, capture_output=True, errors="replace")
    if proc.returncode:
        if (driver == "mx" and kind != "pss" and proc.returncode == 69
                and "analysis.mixed_signal.discrete_state" in proc.stdout + proc.stderr):
            return None
        raise ValueError(f"{stem} failed: {proc.stderr[-500:]}")
    suffix = "" if kind == "pss" else f".{kind}-001"
    path, = folder.glob(stem+"*"+suffix+".csv") if kind != "pss" else [folder / (stem+".csv")]
    with path.open(encoding="utf-8-sig", newline="") as f:
        return [r for r in csv.DictReader(f) if not next(iter(r.values())).startswith("#")]


def qualify(exe, root):
    results = {}
    source = Path(__file__).resolve().parent.parent / "tests/mixed-corpus/c11-sc"
    deck = shutil.copytree(source, root / "clock") / "deck"
    samples = run(exe, deck, "mx", "pss")
    results["verilog_pss_max_output_error_v"] = max(abs(float(r["V(OUT)"]) - .5) for r in samples)
    if results["verilog_pss_max_output_error_v"] > 1e-6:
        raise ValueError("Verilog PSS did not retain 0.5 V")
    for kind in ("pac", "pnoise"):
        supported = run(exe, deck, "mx", kind) is not None
        results["verilog_"+kind] = "needs comparison" if supported else "unsupported discrete state"
    for temp, ron, vcc, extra in [(27,1000,1.8,0), (-40,500,1.98,0), (125,2000,1.62,1)]:
        work = shutil.copytree(source, root / str(temp))
        deck = work / "deck"
        net = work / "net/sc_pulse.cir"
        circuit = net.read_text().replace("ron=1k", f"ron={ron}").replace("vcc=1.8", f"vcc={vcc}")
        if extra:
            circuit += f"\nCload out 0 {extra}p\n"
        net.write_text(circuit + f"\n.temp {temp}\n")
        pac = run(exe, deck, "pulse", "pac")
        noise = run(exe, deck, "pulse", "pnoise")
        if len(pac) != 31 or len(noise) != 37:
            raise ValueError("Incomplete switched-capacitor frequency sweeps")
        c = (9 + extra)*1e-12
        a = c / (c+1e-12)
        errors = []
        for r in pac:
            f = float(r["offset_frequency"])
            z = math.tau*f/1e6
            # The held output updates 40 ns after sampling. Include the ZOH's
            # half-cycle delay, input tracking lag and charge sharing lag.
            lag = .54 + 1e6*ron*1e-12*(1+a)
            expected = (1-a)/(1-a*cmath.exp(-1j*z)) * math.sin(z/2)/(z/2)*cmath.exp(-1j*lag*z)
            actual = complex(float(r["Re(V(OUT):sb0)"]), float(r["Im(V(OUT):sb0)"]))
            errors.append(abs(actual/expected-1))
        psd = []
        for r in noise:
            z = math.tau*float(r["offset_frequency"])/1e6
            # The sample variance is kT/Cout. Lag-one autocorrelation is
            # the same charge-retention fraction a that sets the signal pole.
            expected = (2*1.380649e-23*(273.15+temp)/c/1e6 * (1-a*a)
                        / abs(1-a*cmath.exp(-1j*z))**2)
            psd.append(abs(float(r["output_noise"])/expected-1))
        if not all(math.isfinite(x) for x in errors+psd):
            raise ValueError("nonfinite switched-capacitor result")
        results[f"pulse_{temp}C"] = dict(ron=ron, vcc=vcc, extra_load_pf=extra,
                                        gain_error=max(errors), noise_error=max(psd))
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="rf-sc-") as tmp:
        values = qualify(args.executable.resolve(strict=True), Path(tmp))
    args.out.write_text(json.dumps(values, indent=2, allow_nan=False)+"\n")
    print(values)
    if any(max(v["gain_error"], v["noise_error"]) > 1e-4 for v in values.values() if isinstance(v, dict)):
        raise SystemExit(1)
