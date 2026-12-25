"""Validate native JIT Verilog-A RF results on the timing workloads."""
import argparse
import csv
import json
import math
from pathlib import Path
import shutil
import subprocess
import tempfile

from benchmark import decks


def qualified(exe, root, text, devices):
    shutil.copyfile(Path(__file__).with_name("decks") / "rfcell.va", root / "rfcell.va")
    (root / "model.cir").write_text(text)
    result = subprocess.run([exe, "--isolated", "run", "model.cir", "-f", "csv", "-o", "model.csv"],
                            cwd=root, timeout=60, capture_output=True, text=True, errors="replace")
    if result.returncode or "native JIT" not in result.stdout + result.stderr:
        raise ValueError(result.stdout + result.stderr)

    def rows(kind, size):
        path, = root.glob(f"model.*.{kind}-001.csv")
        with path.open(newline="") as f:
            values = list(csv.DictReader(line for line in f if not line.startswith("#")))
        if len(values) != size:
            raise ValueError((kind, len(values)))
        return values

    def h(f):
        return 1 / (1 + 2j * math.pi * f * 1e-7)

    def check(value, limit):
        if not abs(value) < limit:
            raise ValueError((value, limit))
        return abs(value)

    errors = []
    for k, row in enumerate(rows("hb", 17)):
        check(float(row["frequency"]) - k * 1e6, 1e-6)
        v = complex(float(row["Re(V(OUT))"]), float(row["Im(V(OUT))"]))
        errors.append(check(v - (-0.7j * h(1e6) if k == 1 else 0), 1e-9))
    transfer = []
    for k, row in enumerate(rows("pxf", 101)):
        f = 1000 + 3990 * k
        check(float(row["offset_frequency"]) - f, 1e-6)
        value = complex(float(row["Re(H(sb0->sb0))"]), float(row["Im(H(sb0->sb0))"]))
        transfer.append(check(value - h(f), 1e-9))
    psd = []
    reference = 4 * 1.380649e-23 * 300 * 1000
    for k, row in enumerate(rows("pnoise", 21)):
        f = 1000 * 10**(k/10)
        check(float(row["offset_frequency"]) - f, 1e-6)
        expected = reference * abs(h(f))**2
        psd.append(check(float(row["input_referred_noise"]) / reference - 1, 1e-8))
        psd.append(check(float(row["output_noise"]) / expected - 1, 1e-8))
        terms = [float(v) for key, v in row.items() if key.startswith("contribution:")]
        if len(terms) != devices:
            raise ValueError("missing noise contributors")
        for term in terms:
            psd.append(check(term * devices / expected - 1, 1e-8))
    return dict(devices=devices, max_hb_error_v=max(errors), max_pxf_error=max(transfer),
                max_relative_psd_error=max(psd))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    report = []
    for case, deck, _ in decks():
        if case.startswith("va"):
            with tempfile.TemporaryDirectory(prefix="rf-jit-") as folder:
                report.append(qualified(args.exe.resolve(), Path(folder), deck, int(case[2:])))
    if len(report) != 2:
        raise ValueError("missing JIT workload")
    args.out.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")
