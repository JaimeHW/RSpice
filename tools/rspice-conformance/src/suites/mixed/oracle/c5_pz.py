"""C5 PZ capture only. Requires the pinned ngspice build and NumPy 2.6.0.

A second setup pass in ngspice 46's .pz loses the BSIM4 gate resistance
nodes in this deck. Use the same bias and all 14 dynamic coordinates in
AC. Recover the linear equations on two grids and two sparse solvers,
then predict every state on independent samples, including the notch.
The checked-in reference is consumed without Python or ngspice.
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

try:
    import numpy as np
except ImportError:
    sys.exit("Set RSPICE_ORACLE_PYTHON to a Python environment with NumPy 2.6.0.")

SITES = "vref nb tail d1 og vout co mp#gate m4#gate m3#gate m2#gate m1#gate mt#gate mb#gate".split()
ORDER = len(SITES)
CUTOFF = 2 * np.pi * 1e8


def require(ok, message):
    if not ok:
        raise ValueError(message)


def distance(a, b):
    require(len(a) == len(b) == ORDER, "missing or extra roots")
    require(np.isfinite([a, b]).all() and np.all(np.abs([a, b]) > 0), "invalid roots")
    match = abs(a[:, None] / b[None, :] - 1)
    require(len(set(match.argmin(axis=0))) == ORDER, "non-bijective root match")
    return float(match.min(axis=0).max())


def roots(A, B):
    # det(t B - A) = 0. With t = 1/s the two eigenproblems are
    # equivalent. Use the better resolved end of each spectrum.
    lo = 1 / np.linalg.eigvals(np.linalg.solve(B, A))
    hi = np.linalg.eigvals(np.linalg.solve(A, B))
    require(distance(lo, hi) < 1e-3, "incompatible inverse pencils")
    mid = np.sqrt(np.min(abs(lo)) * np.max(abs(hi)))
    r = np.concatenate((lo[abs(lo) <= mid], hi[abs(hi) > mid]))
    require(distance(r, np.conj(r)) < 1e-9, "broken conjugate pair")
    require(np.count_nonzero(abs(r) <= CUTOFF) == 4, "in-band root count")
    require(np.all(abs(abs(r) / CUTOFF - 1) > 1e-3), "ambiguous band edge")
    return r


def infer(ac):
    # For unit excitation X(s) = Vnodes(s) / Vvin(s). Eliminate all
    # algebraic rows and divide by s. Then t X = A X + a + t b.
    f = ac["frequency"].real
    require(np.max(abs(ac["v(vin)"] - 1)) < 1e-12, "unit drive")
    x = np.array([ac["v(" + name + ")"] for name in SITES])
    t = 1 / (2j * np.pi * f)

    def stacked(v):
        weighted = v.T * np.sqrt(f)[:, None]
        return np.vstack((weighted.real, weighted.imag))

    lhs = stacked(np.vstack((x, np.ones_like(t), t)))
    rhs = stacked(t * x)
    norms = np.linalg.norm(lhs, axis=0)
    require(np.all(norms > 0) and np.all(np.isfinite(norms)), "zero or nonfinite state")
    m, res, rank, sig = np.linalg.lstsq(lhs / norms, rhs, rcond=None)
    require(rank == ORDER + 2 and sig[-1] > 1e-9, "rank")
    residual = float(np.max(np.sqrt(res) / np.linalg.norm(rhs, axis=0)))
    require(residual < 1e-6, "dynamic equation residual")
    m = (m / norms[:, None]).T
    A, a, b = m[:, :ORDER], m[:, ORDER], m[:, ORDER + 1]
    k = SITES.index("vout")
    poles = roots(A, np.eye(ORDER))
    # Cramer's rule replaces the Vout column of tI - A with a+t b.
    B, D = A.copy(), np.eye(ORDER)
    B[:, k], D[:, k] = -a, b
    zeros = roots(B, D)
    require(np.all(poles.real < 0) and np.sum(zeros.real > 0) == 2, "pole/zero signs")
    require(abs(b[k]) > 1e-9, "DC transfer vanishes")
    return poles, zeros, float(b[k]), (float(sig[-1]), residual), (A, a, b)


def transfer(roots, f):
    p, z, gain = roots[:3]
    s = 2j * np.pi * f[:, None]
    return gain * np.prod(1 - s / z, axis=1) / np.prod(1 - s / p, axis=1)


def verify(a, b, holdout):
    first, second = infer(a), infer(b)
    drift = max(distance(x, y) for x, y in zip(first[:2], second[:2]))
    require(drift < 1e-4 and abs(first[2] / second[2] - 1) < 1e-6, "inconsistent pencils")
    require(len(holdout) == 4, "incomplete validation grids")
    worst = worst_state = 0.0
    for ac in holdout:
        f, h = ac["frequency"].real, ac["v(vout)"]
        t = 1 / (2j * np.pi * f)
        nodes = np.stack([ac["v(" + n + ")"] for n in SITES]).T
        require(np.max(abs(ac["v(vin)"] - 1)) < 1e-12, "unit drive")
        require(np.min(abs(h)) > 1e-8, "indeterminate relative response")
        for solution in (first, second):
            err = float(np.max(abs(transfer(solution, f) / h - 1)))
            require(err < 1e-6, "held-out transfer")
            worst = max(worst, err)
            # A high-frequency pole and zero almost cancel at Vout.
            # Verify every independent dynamic node.
            A, a, b = solution[4]
            y = np.linalg.solve(
                t[:, None, None] * np.eye(ORDER) - A, (a + t[:, None] * b)[:, :, None]
            )[:, :, 0]
            delta = np.max(abs(y - nodes), axis=0) / np.max(abs(nodes), axis=0)
            require(np.max(delta) < 1e-5, "held-out states")
            worst_state = max(worst_state, float(np.max(delta)))
    return (*first[:3], (drift, worst, worst_state, first[3], second[3]))


SHA = {
    "oracle/mx.pz.o5.ngspice.cir": "adc3e91111c6efb8cf7ac8714f616cac23d92b6d3527519f95026a3522d60ecf",
    "net/models-bsim4.cir": "85137764a68894a8e8c7d3733a6ab8f50d32bdbbda86960ae16750fdc4c0fd24",
    "net/ldo_body.inc": "b08adac811dc9ab8dce9dc557082b1a5534affb8dc7881383664a986304c0c2d",
    "net/ldo.cir": "4dc07ffedc3337de357b091138329b5a288918fd30c01f8f36184d55fd829707",
}
GRIDS = {
    "wide": ("dec 31 1 1e16", 10.0 ** (np.arange(497) / 31)),
    "offset": ("dec 23 1.127 1.004e16", np.geomspace(1.127, 1.004e16, 367)),
    "notch": ("lin 503 6.8e4 1.3e5", np.linspace(6.8e4, 1.3e5, 503)),
}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(root):
    files = {name: (root / name).read_text(encoding="ascii") for name in SHA}
    return files


def parse(path, wanted):
    head, data = path.read_text().split("Values:\n")
    require("Plotname: AC Analysis\nFlags: complex\n" in head, "missing AC")
    names = [s.split()[1] for s in head.split("Variables:\n")[1].splitlines()]
    require(len(set(names)) == len(names) == 38, "missing or extra phasors")
    rows = [complex(*map(float, s.split()[-1].split(","))) for s in data.splitlines() if s.strip()]
    values = np.array(rows).reshape(len(wanted), len(names))
    require(np.isfinite(values).all(), "nonfinite AC output")
    ac = dict(zip(names, values.T))
    require(np.max(abs(ac["frequency"] / wanted - 1)) < 1e-10, "wrong AC frequencies")
    return ac


def run(exe, files):
    require({n: digest(t.encode()) for n, t in files.items()} == SHA, "changed C5 netlist")
    osdi = exe.parent.parent / "lib/ngspice/juncap200.osdi"
    require(
        digest(exe.read_bytes())
        == "86c9ea5f645ca919e305639fa7bdb522355364c424d14e197f1ade617feb3453",
        "unrecognized ngspice",
    )
    library = osdi.read_bytes()
    require(
        digest(library) == "55972abf968b2cd58eed7adf95af4a6c0acd058196fa2bc5ae70668fced62af2",
        "unrecognized OSDI",
    )
    environment = os.environ.copy()
    for name in ("SPICE_SCRIPTS", "ngspice_vpath"):
        environment.pop(name, None)
    base = files["oracle/mx.pz.o5.ngspice.cir"].split(".pz vin 0 vout 0 vol pz\n")[0]
    ac = {}
    with tempfile.TemporaryDirectory() as tmp:
        deck = Path(tmp) / "oracle"
        deck.mkdir()
        (deck / "juncap200.osdi").write_bytes(library)
        (Path(tmp) / "net").mkdir()
        for name, text in files.items():
            (Path(tmp) / name).write_bytes(text.encode())
        for method in ("sparse", "klu"):
            for grid, (command, wanted) in GRIDS.items():
                name = f"{method}-{grid}"
                text = (
                    f"{base}.options {method}\n.ac {command}\n.control\npre_osdi ./juncap200.osdi\n"
                )
                text += f"set numdgt=17\nset filetype=ascii\nrun\nwrite {name}.raw all\nquit\n.endc\n.end\n"
                (deck / "job.cir").write_bytes(text.encode())
                proc = subprocess.run(
                    [exe, "--no-spiceinit", "job.cir"],
                    stdin=subprocess.DEVNULL,
                    text=True,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    cwd=deck,
                    timeout=30,
                    check=True,
                    env=environment,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                )
                require("Using " + method.upper() in proc.stdout, "solver mismatch")
                require(
                    not re.search(
                        "(?i)error|iteration limit|convergence.*fail|abort|fatal|not found|giving up",
                        proc.stdout,
                    ),
                    "failed AC",
                )
                ac[name] = parse(deck / (name + ".raw"), wanted)
    return ac


def evaluate(ac):
    return verify(
        ac["sparse-wide"],
        ac["klu-offset"],
        [ac[k] for k in ("klu-wide", "sparse-offset", "sparse-notch", "klu-notch")],
    )


if __name__ == "__main__":
    require(np.__version__ == "2.6.0", "This capture uses NumPy 2.6.0. Set RSPICE_ORACLE_PYTHON.")
    root = Path(sys.argv[1]).resolve()
    exe = Path(sys.argv[2]).resolve()
    poles, zeros, _, _ = evaluate(run(exe, read(root)))

    def ordered(values):
        return [[v.real, v.imag] for v in sorted(values, key=lambda v: (abs(v), v.imag))]

    print(json.dumps([ordered(poles), ordered(zeros)], allow_nan=False))
