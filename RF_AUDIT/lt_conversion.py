"""Check signed conversion by coherent LTspice transient integration.

Each circuit is exactly linear in its probe. A physical sine tone therefore
measures the derivative, without subtracting two large signals. Its conjugate
cannot land on the measured sideband because the offsets are 1% or 2% of LO.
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

DECKS = Path(__file__).with_name("decks")


def reference(lt, folder, text, carrier, offset, band, steps):
    base = text.split(".HB")[0].split(".PSS")[0]
    old, new = ("Vrf rf 0 DC 1", "Vrf rf 0") if band == 2 else ("V1 in 0 0", "V1 in 0")
    source = base.replace(old, f"{new} SIN(0 1 {offset})")
    if source == base:
        raise ValueError("source was not replaced")
    duration = 100 / carrier
    dt = 1 / (steps * carrier)
    net = folder / "tran.cir"
    net.write_text(source + f".save V(out)\n.options plotwinsize=0 reltol=1e-9 vntol=1e-10 abstol=1e-14\n.tran 0 {duration} 0 {dt}\n.end\n")
    subprocess.run([lt, "-b", net.name], cwd=folder, timeout=45, check=True,
                   creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    meta, raw = net.with_suffix(".raw").read_bytes().split("Binary:\n".encode("utf-16-le"), 1)
    meta = meta.decode("utf-16-le")
    if "nocompression" not in meta or "FastAccess" in meta:
        raise ValueError("unexpected raw format")
    names = [s.split()[1].lower() for s in meta.split("Variables:\n")[1].splitlines()]
    if names != ["time", "v(out)"]:
        raise ValueError(names)
    count, total, last, prev = 0, 0j, 0.0, 0j
    omega = math.tau * (offset + band * carrier)
    for t, v in struct.iter_unpack("<df", raw):
        if t < last or t-last > 1.001 * dt:
            raise ValueError("invalid integration step")
        sample = v * cmath.exp(-1j * omega * t)
        total += (t - last) * (prev + sample)
        last, prev = t, sample
        count += 1
    if not math.isclose(last, duration, rel_tol=1e-11):
        raise ValueError("incomplete transient")
    # Trapezoid factor 1/2 cancels the sine's two-sided coefficient -j/2.
    return 1j * total / duration, count


def compare(exe, lt, folder, case, band, expected):
    carrier = 1000 if band == 2 else 1000000
    text = (DECKS / (case + ".cir")).read_text()
    (folder / "test.cir").write_text(text)
    subprocess.run([exe, "--isolated", "run", "test.cir", "-o", "test.csv", "-f", "csv"],
                   cwd=folder, capture_output=True, check=True, timeout=60)
    paths = sorted(folder.glob("test*.pac-*.csv")) + sorted(folder.glob("test*.pxf-*.csv"))
    if len(paths) != (4 if case == "chain" else 1):
        raise ValueError((case, list(folder.iterdir())))
    comparisons = []
    for i in range(2):
        offset = carrier * (i+1) // 100
        with tempfile.TemporaryDirectory(prefix="rf-tone-") as stage:
            coarse, _ = reference(lt, Path(stage), text, carrier, offset, band, 512)
        with tempfile.TemporaryDirectory(prefix="rf-tone-") as stage:
            fine, count = reference(lt, Path(stage), text, carrier, offset, band, 1024)
        if not (abs(fine - expected) < 1e-6 and abs(fine - coarse) < 1e-6):
            raise ValueError((case, offset, coarse, fine, expected))
        for path in paths:
            kind = path.name.split(".")[-2]
            label = f"V(OUT):sb{band}" if kind.startswith("pac") else f"H(sb0->sb{band})"
            with path.open(newline="") as f:
                rows = list(csv.DictReader(line for line in f if not line.startswith("#")))
            if len(rows) != 2 or float(rows[i]["offset_frequency"]) != offset:
                raise ValueError("unexpected transfer sweep")
            value = complex(float(rows[i][f"Re({label})"]), float(rows[i][f"Im({label})"]))
            if not (abs(value - expected) < 1e-8 and abs(value - fine) < 1e-6):
                raise ValueError((case, kind, value, fine))
            comparisons.append(dict(case=case, analysis=kind, offset_hz=offset, band=band,
                                    lt_samples=count, lt=[fine.real, fine.imag], lt_change=abs(fine-coarse),
                                    rspice=[value.real, value.imag], abs_error=abs(value-fine)))
    return comparisons


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--lt", type=Path, default=Path(os.getenv("LOCALAPPDATA", ".")) /
                        "Programs/ADI/LTspice/LTspice.exe")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    results = []
    for name, n, target in [("pac11", 1, -0.5j), ("chain", 0, 0.375),
                            ("casmix16_2", 2, 0), ("casmix32_2", 2, 0)]:
        with tempfile.TemporaryDirectory(prefix="rf-cvt-") as tmp:
            results.extend(compare(args.exe.resolve(), args.lt.resolve(), Path(tmp), name, n, target))
    args.out.write_text(json.dumps(results, indent=2, allow_nan=False) + "\n")
