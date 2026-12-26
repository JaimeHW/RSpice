"""Compare independent LTspice transient currents to RSpice HB (nominal) and shooting PSS.

Uses LTspice's uncompressed real transient file (double time, single values)
and trapezoidal integration over four periods. The sign convention is exp(-jwt).
"""
import argparse
import cmath
import csv
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent


def coefficients(raw):
    header, payload = raw.read_bytes().split("Binary:\n".encode("utf-16-le"), 1)
    meta = header.decode("utf-16-le")
    if "nocompression" not in meta or "FastAccess" in meta:
        raise ValueError("Expected LTspice uncompressed time-major data")
    names = [line.split()[1].lower() for line in meta.split("Variables:\n")[1].splitlines()]
    current = names.index("i(vd)")
    frames = list(struct.iter_unpack("<d" + "f" * (len(names)-1), payload))
    omega = 1000*math.tau
    scale = frames[-1][0] - frames[0][0]
    if abs(scale-0.004) > 1.e-14:
        raise ValueError("Transient does not cover four periods")

    def project(n):
        return sum((b[0]-a[0])*(a[current]*cmath.exp(-1j*n*omega*a[0])
                   + b[current]*cmath.exp(-1j*n*omega*b[0])) for a,b in zip(frames, frames[1:]))/(2*scale)
    return project(0).real, project(1)


def simulate(lt, rspice, work, case, bias, temperature):
    name = f"{case}_{bias:g}_{temperature:g}".replace(".", "_")
    text = (HERE / "decks" / (case+".cir")).read_text().replace("SIN(-3", f"SIN({bias:g}")
    text = text.replace(".end", f".temp {temperature}\n.end")
    source = work / (name + ".cir")
    source.write_text(text.replace(".HB 1k HARMS=4", ".tran 1u 4m 0 0.5u\n.options plotwinsize=0"))
    subprocess.run([lt, "-b", source.name], check=True, cwd=work, timeout=40,
                   creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    dc, h = coefficients(source.with_suffix(".raw"))
    version = source.with_suffix(".log").read_text(errors="replace").splitlines()[0]
    # Exact HB presently requires T=TNOM. Exercise temperature scaling
    # through the time-domain solver, explicitly recording the method.
    method = "HB" if temperature == 27 else "PSS"
    if method == "PSS":
        text = text.replace(".HB 1k HARMS=4", ".PSS FUND=1k HARMS=4 POINTS=128")
    source.write_text(text)
    subprocess.run([rspice, "--isolated", "run", source.name, "-o", name+".csv", "-f", "csv"],
                   cwd=work, check=True, capture_output=True, timeout=60)
    file, = work.glob(name+"*.csv")
    with file.open(encoding="utf-8-sig", newline="") as infile:
        rows = csv.DictReader(infile)
        if method == "HB":
            dc0 = float(next(rows)["Re(I(VD))"])
            first = next(rows)
            # HB uses a one-sided peak phasor. A two-sided Fourier bin is half of it.
            h0 = complex(float(first["Re(I(VD))"]), float(first["Im(I(VD))"])) / 2
        else:
            y = [float(r["I(VD)"]) for r in rows if not next(iter(r.values())).startswith("#")][:-1]
            dc0 = sum(y)/len(y)
            h0 = sum(v * cmath.exp(-1j*math.tau*i/len(y)) for i,v in enumerate(y))/len(y)
    return dict(version=version, method=method, deck=case, gate_v=bias, temperature_c=temperature,
                lt_dc=dc, lt_h1=[h.real,h.imag], rspice_dc=dc0, rspice_h1=[h0.real,h0.imag],
                dc_abs_error=abs(dc-dc0), h1_abs_error=abs(h-h0))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rspice", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--lt", type=Path, default=Path(os.getenv("LOCALAPPDATA", ".")) /
                        "Programs/ADI/LTspice/LTspice.exe")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="rf-tran-") as tmp:
        rows = [simulate(args.lt.resolve(), args.rspice.resolve(), Path(tmp), case, bias, temp)
                for case in ("jhb", "jflip") for bias in (-3.0, -2.75) for temp in (27, -40, 125)]
    args.out.write_text(json.dumps(rows, indent=2, allow_nan=False)+"\n")
    for row in rows:
        print(row["deck"], row["gate_v"], row["temperature_c"],
              f'DC err {row["dc_abs_error"]:.4g} A, H1 err {row["h1_abs_error"]:.4g} A')
    if any(max(r["dc_abs_error"], r["h1_abs_error"]) > 1e-8 for r in rows):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
