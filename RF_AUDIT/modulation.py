"""Q03 checks for a two-tone PA and a modulated carrier. Python 3.10+, stdlib.

Run with a built rspice executable and optionally --out NEW_DIRECTORY to
keep the decks, logs, CSV data and summary.json, or --out report.json
to save only the summary. Exit 1 means a numerical
discrepancy, 2 an incomplete run. The process and parasitic variants are
synthetic circuit controls, with no foundry or commercial-solver data.

The PA uses a memoryless compressing transconductance and an RC output
network. HB peak phasors and QPSS signed Fourier coefficients are each
checked against independent quadrature. The envelope test checks actual
transient continuation from a frozen carrier at every accepted sample.
It also projects the AM spectrum on the nonuniform time grid.
"""

import argparse
import cmath
import csv
import hashlib
import itertools
import json
import math
import subprocess
import tempfile
import time
from dataclasses import asdict, dataclass
from pathlib import Path


@dataclass(frozen=True)
class Corner:
    name: str
    process_gain: float
    supply: float
    temperature: int
    parasitics: bool = False

    @property
    def load(self):
        return 50 * (1 + 0.001 * (self.temperature - 27))


CORNERS = (
    Corner("nominal", 1.0, 1.8, 27),
    Corner("slow_hot", 0.9, 1.62, 85),
    Corner("fast_cold", 1.1, 1.98, -40),
    Corner("parasitic", 1.0, 1.8, 27, True),
)
FC, FM = 1_000_000, 25_000
F2 = 1_010_000
PA_ABS_V, PA_REL = 1e-9, 1e-7
ENV_MAX_V = {5: 8e-5, 2.5: 2.5e-5}
ENV_ORIGIN_V = 1e-8


def common(corner):
    return f""".temp {corner.temperature}
.options tnom=27
Vdd supply 0 {corner.supply}
Rb supply 0 10k
RL out 0 50 TC1=0.001
CL out 0 1n"""


def simulate(exe, root, name, deck):
    work = root / name
    work.mkdir()
    (work / "test.cir").write_text(deck, encoding="ascii")
    cmd = [exe, "--isolated", "run", "test.cir", "--spice-dialect", "best",
           "-o", "result.csv", "-f", "csv"]
    with (work / "run.log").open("wb") as log:
        start = time.perf_counter()
        run = subprocess.run(cmd, cwd=work, stdout=log, stderr=subprocess.STDOUT, timeout=30)
        elapsed = time.perf_counter() - start
    if run.returncode:
        detail = (work / "run.log").read_text(encoding="utf-8", errors="replace")[-800:]
        raise RuntimeError(f"{name} exited {run.returncode}\n{detail}")
    return work, elapsed


def rows(work, analysis):
    # A .TEMP run includes the run ID in each output filename.
    path, = work.glob(f"*.{analysis}-001.csv")
    with path.open(encoding="utf-8-sig", newline="") as source:
        for row in csv.DictReader(source):
            if not row or (next(iter(row.values())) or "").startswith("#"):
                continue
            data = {k: float(v) for k, v in row.items()}
            if not all(math.isfinite(v) for v in data.values()):
                raise ValueError(f"nonfinite sample in {path.name}")
            yield data


def voltage(row):
    return complex(row["Re(V(OUT))"], row["Im(V(OUT))"])


def pa_reference(corner):
    # Integrate over two independent phases. A cubic has degree at most
    # three along either axis, so 16 samples cannot alias at the checked bins.
    phases = [math.tau * j / 16 for j in range(16)]
    samples = []
    for a, b in itertools.product(phases, repeat=2):
        x = 0.1 * math.sin(a) + 0.085 * math.sin(b)
        current = corner.supply * corner.process_gain * (0.085*x + 0.02*x**2 - 0.42*x**3)
        samples.append((a, b, current))
    for m, n in itertools.product(range(-3, 4), repeat=2):
        freq = m * FC + n * F2
        current = sum(i * cmath.exp(-1j * (m*a + n*b)) for a, b, i in samples) / len(samples)
        # The optional lead resistor connects the shunted drain to the load.
        jw = 1j * math.tau * freq
        y = 1 / corner.load + jw * 1e-9
        if corner.parasitics:
            y += jw * 100e-12 * (1 + 2.5 * y)
        yield (m, n), freq, current / y


def pa(exe, root, corner):
    node = "drain" if corner.parasitics else "out"
    lead = "Rlead drain out 2.5\nCpar drain 0 100p" if corner.parasitics else ""
    work, elapsed = simulate(exe, root, "pa_" + corner.name, f"""* Two-tone gain-compressing PA
{common(corner)}
.options reltol=1e-8
V1 in 0 SIN(0 0.1 1meg) TONE(0.085 1.01meg)
Rin in 0 1k
Bpa 0 {node} I={corner.process_gain}*V(supply)*(0.085*V(in)+0.02*V(in)*V(in)-0.42*V(in)*V(in)*V(in))
{lead}
.HB 1meg 1.01meg HARMS=3
.QPSS 1meg 1.01meg HARMS=(3,3) POINTS=(9,9) SOLVER=DIRECT RELTOL=1e-10
.end
""")
    ref = {key: (freq, v) for key, freq, v in pa_reference(corner)}
    hb_ref = {freq: v if freq == 0 else 2*v for freq, v in ref.values() if freq >= 0}
    hb = list(rows(work, "hb"))
    qp = list(rows(work, "qpss"))
    if [r["frequency"] for r in hb] != list(range(0, 3*F2 + 1, F2 - FC)):
        raise ValueError("incomplete or shifted HB frequency axis")
    by_key = {(r["tone_index(1)"], r["tone_index(2)"]): r for r in qp}
    if len(qp) != len(ref) or by_key.keys() != ref.keys():
        raise ValueError("QPSS tuple coverage or multiplicity changed")
    for key, (freq, _) in ref.items():
        if by_key[key]["frequency"] != freq:
            raise ValueError(f"wrong signed frequency at {key}")
    # Check every retained tuple and HB harmonic, including expected zeros.
    errors = {"hb_bins": len(hb), "qpss_bins": len(qp), "cli_wall_s": elapsed}
    for label, pairs in (
        ("hb", [(voltage(r), hb_ref.get(r["frequency"], 0j)) for r in hb]),
        ("qpss", [(voltage(by_key[k]), v) for k, (_, v) in ref.items()]),
    ):
        errors[label + "_peak_error_v"] = max(abs(v-r) for v, r in pairs)
        errors[label + "_tolerance_ratio"] = max(abs(v-r)/(PA_ABS_V + PA_REL*abs(r)) for v, r in pairs)
    # HB exports physical peak phasors, QPSS signed Fourier coefficients.
    tones = {r["frequency"]: voltage(r) for r in hb}
    errors["rectified_v"] = tones[0].real
    errors["difference_peak_v"] = abs(tones[F2 - FC])
    errors["fundamental_dbm"] = [
        10 * math.log10(abs(tones[f])**2 / (2 * corner.load * 1e-3)) for f in (FC, F2)
    ]
    errors["im3_dbc"] = [
        20 * math.log10(abs(tones[2*a-b]) / abs(tones[a])) for a, b in ((FC, F2), (F2, FC))
    ]
    passed = max(errors["hb_tolerance_ratio"], errors["qpss_tolerance_ratio"]) <= 1
    return passed, errors


def envelope(exe, root, corner):
    # The engine continues a transient from the HB carrier. At t=0 the
    # capacitor holds the frozen-carrier voltage. The modulation sidebands
    # therefore require a decaying correction to the stationary AM response.
    load = corner.load
    if corner.parasitics:
        load = 1 / (1/load + 1/1000)
    tau = load * (1.1e-9 if corner.parasitics else 1e-9)
    gm = 0.011 * corner.process_gain * corner.supply

    def transfer(f):
        return gm * load / (1 + 1j * math.tau * f * tau)

    phasors = {FC: -1j * transfer(FC), FC-FM: 0.25 * transfer(FC-FM),
               FC+FM: -0.25 * transfer(FC+FM)}
    initial = phasors[FC].real
    correction = initial - sum(p.real for p in phasors.values())
    extra = "Cpar out 0 100p\nRleak out 0 1k" if corner.parasitics else ""
    levels = []
    for ns in ENV_MAX_V:
        work, elapsed = simulate(exe, root, f"env_{corner.name}_{ns}ns", f"""* Frozen carrier then 50% AM
{common(corner)}
.options reltol=1e-6
Vrf rf 0 SIN(0 1 1meg)
Vmod mod 0 SIN(1 0.5 25k)
Rrf rf 0 1k
Rm mod 0 1k
B1 0 out I=0.011*{corner.process_gain}*V(rf)*V(mod)*V(supply)
{extra}
.HB 1meg HARMS=5 SOURCE1=Vrf
.ENVELOPE TSTOP=40u MAXSTEP={ns}n FREEZE=(Vmod)
.end
""")
        frozen = list(rows(work, "hb"))
        if [r["frequency"] for r in frozen] != [n * FC for n in range(6)]:
            raise ValueError("unexpected frozen carrier grid")
        carrier_error = max(abs(voltage(r) - (phasors[FC] if r["frequency"] == FC else 0j))
                            for r in frozen)
        peak = drive_error = 0.0
        last = None
        count = 0
        projected = dict.fromkeys(phasors, 0j)
        prior = {}
        for row in rows(work, "env"):
            t = row["time"]
            if last is None:
                if t != 0:
                    raise ValueError("missing envelope origin")
                origin_error = abs(row["V(OUT)"] - initial)
            elif not 0 < t - last <= ns * 1e-9 * (1 + 1e-9):
                raise ValueError("unordered or undersampled envelope")
            startup = correction * math.exp(-t / tau)
            expected = startup
            for f, phasor in phasors.items():
                rotation = cmath.exp(1j * math.tau * f * t)
                expected += (phasor * rotation).real
                # Remove only the known startup transient before projection.
                # For peak phasors, 2/T cancels the trapezoid's factor 1/2.
                value = (row["V(OUT)"] - startup) * rotation.conjugate()
                if last is not None:
                    projected[f] += (prior[f] + value) * (t - last) * FM
                prior[f] = value
            last = t
            count += 1
            peak = max(peak, abs(row["V(OUT)"] - expected))
            drive_error = max(drive_error, abs(row["V(MOD)"] - 1 - 0.5*math.sin(math.tau*FM*t)),
                              abs(row["V(RF)"] - math.sin(math.tau*FC*t)))
        if last is None or abs(last - 1/FM) > 1e-15:
            raise ValueError("envelope does not cover one modulation period")
        levels.append(dict(max_step_ns=ns, samples=count, peak_error_v=peak, cli_wall_s=elapsed,
                           phasor_error_v_by_hz={f: abs(projected[f] - p) for f, p in phasors.items()},
                           carrier_error_v=carrier_error,
                           origin_error_v=origin_error, drive_error_v=drive_error))
    coarse, fine = (r["peak_error_v"] for r in levels)
    passed = fine <= 0.55 * coarse + 1e-10
    for level in levels:
        limit = ENV_MAX_V[level["max_step_ns"]]
        passed &= max(level["peak_error_v"], *level["phasor_error_v_by_hz"].values()) <= limit
        passed &= max(level["carrier_error_v"], level["origin_error_v"],
                      level["drive_error_v"]) <= ENV_ORIGIN_V
    return passed, {"levels": levels}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--out", type=Path, help="JSON file or new folder for raw runs and summary.json")
    args = parser.parse_args()
    exe = args.executable.resolve(strict=True)
    digest = hashlib.sha256()
    with exe.open("rb") as stream:
        for block in iter(lambda: stream.read(1024*1024), b""):
            digest.update(block)
    cases = []
    code = 0
    with tempfile.TemporaryDirectory(prefix="rspice-modulation-") as tmp:
        root = Path(tmp)
        if args.out and args.out.suffix.lower() == ".json":
            report = args.out.resolve()
            report.parent.mkdir(parents=True, exist_ok=True)
        elif args.out:
            root = args.out.resolve()
            root.mkdir(parents=True)
            report = root / "summary.json"
        for corner in CORNERS:
            for check in (pa, envelope):
                try:
                    passed, metrics = check(exe, root, corner)
                    status = "PASS" if passed else "FAIL"
                    code = max(code, int(not passed))
                except (OSError, ValueError, KeyError, TypeError, RuntimeError,
                        ArithmeticError, subprocess.TimeoutExpired, csv.Error) as error:
                    status, metrics, code = "ERROR", {"detail": str(error)}, 2
                cases.append(dict(workflow=check.__name__, corner=asdict(corner),
                                  status=status, metrics=metrics))
                print(status, check.__name__, corner.name, json.dumps(metrics), flush=True)
        summary = {
            "executable_sha256": digest.hexdigest(),
            "script_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
            "thresholds": dict(pa_absolute_v=PA_ABS_V, pa_relative=PA_REL,
                               envelope_max_v_by_step_ns=ENV_MAX_V, frozen_and_drives_v=ENV_ORIGIN_V,
                               envelope_refinement="fine <= 0.55 * coarse + 1e-10 V"),
            "cases": cases,
        }
        if args.out:
            report.write_text(json.dumps(summary, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    return code


if __name__ == "__main__":
    raise SystemExit(main())
