"""Ideal unilateral amplifier with a measured shunt load and optional pad C.

Use the measured ring slot one-port from the scikit-rf 2.3.0 wheel.
Pass the wheel as a file. No package installation or network access is needed.
The amplifier has a noiseless active input match and a thermal 50 ohm output.
This checks RF wave normalization and the noise of the measured network.
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
import subprocess
import tempfile
import zipfile


MEMBER = "skrf/data/ring slot measured.s1p"
DIGEST = "d916949bdcce147e2d246d9674469042f35bc7b79a3e0683b64b5bf9aad20f4d"


def run(exe, folder, data, points, temperature, gm, femtofarads):
    (folder / "load.s1p").write_bytes(data)
    pad = f"Cpad in 0 {femtofarads}f" if femtofarads else ""
    (folder / "lna.cir").write_text(f"""Measured input loading
P1 in 0 PORT=1 Z0=50
P2 out 0 PORT=2 Z0=50
S1 in 0 match passivity=enforce
.model match S TSTONEFILE=load.s1p
Rin in 0 50 noiseless
G21 out 0 in 0 {gm}
Rload out 0 50
{pad}
.temp {temperature}
.sp lin {len(points)} {points[0][0]}g {points[-1][0]}g 1
.end
""")
    proc = subprocess.run([exe, "--isolated", "run", "lna.cir", "-f", "json", "-o", "lna.json"],
                          cwd=folder, capture_output=True, text=True, errors="replace", timeout=30)
    if proc.returncode:
        raise ValueError(proc.stdout + proc.stderr)

    def read(suffix):
        path, = folder.glob("lna.*.sp-001" + suffix + ".json")
        return json.loads(path.read_text(encoding="utf-8"))

    doc = read(".port-noise")
    noise = doc["payload"]["twoPort"]
    kelvin = temperature + 273.15
    if not math.isclose(doc["payload"]["referenceTemperatureKelvin"], kelvin, rel_tol=1e-12):
        raise ValueError("unexpected source normalization temperature")
    covariance = {s["descriptor"]["canonicalName"]: s["values"]["samples"] for s in doc["signals"]}
    signals = {s["descriptor"]["canonicalName"]: s["values"]["samples"] for s in read("")["signals"]}
    if len(points) != len(noise) or len(signals) != 4 or any(len(s) != len(points) for s in signals.values()):
        raise ValueError("incomplete two-port sweep")
    max_wave = max_factor = max_cov = 0.0
    for i, (ghz, re, im) in enumerate(points):
        freq = noise[i]["frequency"]
        # File clocks round the uniform grid to the nearest Hz.
        if not math.isclose(freq, ghz * 1e9, abs_tol=0.5, rel_tol=0):
            raise ValueError("frequency mismatch")
        gamma = complex(re, im)
        y = (1 - gamma) / (1 + gamma) + 2j * math.pi * freq * 50 * femtofarads * 1e-15
        # Input node has two unit conductances in addition to the load.
        # The output transconductance drives two parallel 50 ohm ports.
        gain = -50 * gm / (2 + y)
        for key, expected in (("s(1,1)", -y/(2+y)), ("s(2,1)", gain), ("s(1,2)", 0), ("s(2,2)", 0)):
            observed = signals[key][i]
            err = abs(complex(observed["real"], observed["imaginary"]) - expected)
            if not err < 1e-8:
                raise ValueError((temperature, key, freq, err))
            max_wave = max(max_wave, err)
        # Thermal dissipation of the measured load, plus the output
        # resistor referred to the source through the transducer gain.
        # SP normalizes to the swept source temperature. Check absolute
        # short-circuit PSD independently so this cannot hide a wrong T.
        factor = 1 + y.real + 1 / abs(gain)**2
        unit = 4 * 1.380649e-23 * kelvin / 50
        for key, expected in (("cy(1,1)", y.real), ("cy(2,2)", 1), ("cy(1,2)", 0), ("cy(2,1)", 0)):
            value = covariance[key][i]
            delta = abs(complex(value["real"], value["imaginary"]) / unit - expected)
            if not delta < 1e-8:
                raise ValueError((temperature, key, freq, delta))
            max_cov = max(max_cov, delta)
        err = abs(noise[i]["noiseFactor"] - factor)
        if not err < 1e-8:
            raise ValueError((temperature, freq, noise[i]["noiseFactor"], factor))
        max_factor = max(max_factor, err)
    return dict(temp_c=temperature, gm_s=gm, pad_ff=femtofarads, points=len(points),
                max_abs_complex_s_error=max_wave, max_abs_noise_factor_error=max_factor,
                max_normalized_covariance_error=max_cov)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("wheel", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    with zipfile.ZipFile(args.wheel) as source:
        data = source.read(MEMBER)
    if hashlib.sha256(data).hexdigest() != DIGEST:
        raise ValueError("unexpected one-port measurement")
    points = [tuple(map(float, s.split())) for s in data.decode().splitlines() if s[:1].isdigit()]
    results = []
    for case in ((16.85, 0.20, 0), (-40, 0.22, 0), (125, 0.16, 0), (125, 0.16, 35)):
        with tempfile.TemporaryDirectory(prefix="rf-load-") as root:
            results.append(run(args.exe.resolve(), Path(root), data, points, *case))
    args.out.write_text(json.dumps(dict(source=MEMBER, sha256=DIGEST, cases=results), indent=2) + "\n")


if __name__ == "__main__":
    main()
