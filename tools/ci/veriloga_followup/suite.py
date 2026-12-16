"""Registration, reference fingerprints and independent numerical checks."""

from collections import Counter
from dataclasses import dataclass
import hashlib
import json
import math
from pathlib import Path

from . import models, signals

HERE = Path(__file__).resolve().parent
REFERENCE = HERE / "reference.json"
ROUTES = ("vm", "native", "wasmi", "cli")


@dataclass(frozen=True)
class Case:
    suite: str
    route: str
    name: str
    task: str
    measure: str
    expected: tuple[float, ...]
    request: dict

    @property
    def key(self):
        return f"{self.suite}/{self.route}/{self.name}"

    def rule(self):
        """Returns units and scalar tolerances. All complex components are required."""
        kind = self.request["kind"]
        if kind in ("op", "dc", "tran", "matrix", "idt_rise", "idt_end", "cap_rise", "cap_end"):
            units = ["A" if self.measure == "I" else "V"] * len(self.expected)
        else:
            units = {
                "ac": ["V"] * 4,
                "noise": ["V/sqrt(Hz)"] * 2,
                "dynamic": ["A", "S", "S"],
                "output": ["A"],
                "slope": ["A", "S"],
                "jacobian": ["S"] * 5,
                "wasm": ["status", "A", "S"],
            }[kind]
        if kind == "matrix" or self.suite in ("calculus", "wasm"):
            tolerance = (0, 1e-9)
        elif self.task in {"F1", "F3", "F4", "F5", "F7"} or self.name.startswith("clock_"):
            tolerance = (0, 0)
        else:
            tolerance = {
                "frontend": (1e-8, 1e-9),
                "complex": (1e-7, 1e-9),
                "noise": (1e-6, 1e-9),
                "coupled": (0, 1e-7),
                "pulse": (0, 1e-8),
            }.get(self.suite, (1e-7, 1e-8))
        return {"units": units, "rel": tolerance[0], "abs": tolerance[1]}

    def describe(self):
        return {
            "key": self.key,
            "task": self.task,
            "measure": self.measure,
            "kind": self.request["kind"],
            **self.rule(),
        }

    def check(self, values):
        if not isinstance(values, list) or len(values) != len(self.expected):
            raise ValueError(f"{self.key}: incomplete samples {values}")
        rule = self.rule()
        for i, (actual, expected) in enumerate(zip(values, self.expected, strict=True)):
            if type(actual) not in (float, int) or not math.isfinite(actual):
                raise ValueError(f"{self.key}[{i}]: nonfinite or nonnumeric value {actual!r}")
            if self.suite == "wasm" and i == 0:
                if actual != 0:
                    raise ValueError(f"{self.key}: kernel status {actual}")
                continue
            absolute, relative = rule["abs"], rule["rel"]
            if self.suite == "coupled" and self.request["kind"] == "ac" and i % 2:
                absolute = 1e-10
            good = (
                math.isclose(actual, expected, abs_tol=absolute, rel_tol=relative)
                if relative or not absolute
                else abs(actual - expected) < absolute
            )
            if not good:
                raise Mismatch(f"{self.key}[{i}] {rule['units'][i]}: expected {expected}, got {actual}")
        if (
            self.suite == "coupled"
            and self.request["kind"] == "ac"
            and abs(values[2] - values[0]) > 1e-8
        ):
            raise Mismatch(f"{self.key}: unexpected frequency dependence")


class Mismatch(ValueError):
    """A finite observation disagrees with the reference."""


def register():
    cases = {}

    def emit(suite, route, name, task, measure, expected, **query):
        case = Case(suite, route, name, task, measure, tuple(map(float, expected)), query)
        if case.key in cases or route not in ROUTES or not expected:
            raise ValueError(f"duplicate or invalid observation {case.key}")
        if len(expected) != len(case.rule()["units"]) or not query["source"].strip():
            raise ValueError(f"invalid units or source for {case.key}")
        case.check(list(case.expected))
        cases[case.key] = case

    for generator in (
        models.main_cases,
        models.frontend,
        models.coupled,
        models.pulse,
        models.wasm,
        signals.prior,
        signals.calculus,
        signals.dynamic,
        signals.transfers,
    ):
        generator(emit)
    return cases


def signature(cases):
    """Digest the complete keyed contract, not just totals.

    libm differs in its final bits between platforms. Pin the exact formula
    sources as well as the key, units, tolerances, task and sample layout.
    Arithmetic comparisons use unrounded references on the local host.
    """
    entries = [cases[key].describe() for key in sorted(cases)]
    contract = json.dumps(entries, sort_keys=True, separators=(",", ":")).encode()
    return {
        "total": len(cases),
        "suites": dict(Counter(c.suite for c in cases.values())),
        "routes": dict(Counter(c.route for c in cases.values())),
        "contract_sha256": hashlib.sha256(contract).hexdigest(),
        "generators_sha256": {
            name: hashlib.sha256((HERE / name).read_text(encoding="utf-8").encode()).hexdigest()
            for name in ("models.py", "signals.py")
        },
    }


def inventory():
    cases = register()
    if len(cases) != 1241 or signature(cases) != json.loads(REFERENCE.read_text(encoding="utf-8")):
        raise ValueError("follow-up inventory or formulas differ from the pinned reference")
    return cases


def subset(cases, mode):
    if mode == "principal":
        return {key: c for key, c in cases.items() if c.suite == "main"}
    if mode == "smoke":
        # Reuse the Linux native test build. Exercise all direct and
        # coupled families without spawning a CLI or a second compiler.
        keys = (
            "coupled/native/event_idt_rise",
            "coupled/native/event_cap_end",
            "coupled/native/noise_prefix",
            "coupled/native/match_one_fill",
            "frontend/native/repeat_gain",
            "frontend/native/lexp_diode_1.0",
            "frontend/native/and_bump",
            "frontend/native/case_late",
            "frontend/native/while_rtoi",
            "frontend/native/real_arg_addition",
            "calculus/native/exponent.parameter",
            "calculus/native/flat.max",
            "calculus/native/sqrt.overwritten",
            "calculus/native/tanh.scale",
            "calculus/native/power.huge",
            "dynamic/native/dyn.ddt.addidt0",
            "prior/native/relay/gate=1",
        )
        return {k: cases[k] for k in keys}
    return cases
