# Comparing solver policies

Use [compare.py](compare.py) to isolate the effect of matrix, nonlinear,
timestep and periodic solver choices on a fixed set of Xyce circuits. [xyce.tsv](xyce.tsv)
lists each input deck, the comparison to run and its timeout.

Run from the repository root with a new output directory. The script
requires Python 3.10 or later and declares its `psutil` dependency for `uv`.
Unset `RSPICE_SOLVER`, `RSPICE_PIVREL` and `RSPICE_PIVTOL` first.
On Windows, append `.exe` to the runner path.

```sh
cargo build --release --locked -j 2 -p rspice-conformance --bin rspice-xyce-case-runner
uv run --script tools/rspice-conformance/testdata/solver-policies/compare.py target/release/rspice-xyce-case-runner target/solver-trial --jobs 2
```

Each run records the executable digest in `runner.sha256`, summary statuses
in `outcomes.tsv` and per-case results in `results.jsonl`. The summary flags
a change in transient grid alignment even when the numerical check passes.
A failed reference, skipped case, changed contract or runner failure makes
the trial inconclusive and returns a nonzero status. Candidate mismatches,
timeouts and alignment changes can still produce exit 0. Inspect the summary
before interpreting the results.

## Controlled settings

The ngspice and Xyce case runners take [`--numerical-policy`](../../src/suites/mod.rs).
The default `reference` selects the corresponding simulator's policy in RSpice.
The trial runs that reference, four single-axis variants and `native` (all
four RSpice algorithms). Each single-axis trial keeps the other three
settings at their reference values.

Production runs default to native algorithms regardless of input dialect.
Callers can set `SimulationConfig::with_numerical_policy` before resolving
options. The CLI exposes `--solver-policy rspice`, `--solver-policy ngspice`
and `--solver-policy xyce` separately from the netlist dialect.

| Switch value | Xyce reference | RSpice candidate |
| --- | --- | --- |
| `native-matrix` | KLU with fresh pivots, row-CRS orientation, scaling disabled and backend-faithful errors. Scalar matrices use reciprocal arithmetic. | Auto, reuse pivot sequence, native orientation, adaptive scaling for extreme rows and enhanced recovery. |
| `native-nonlinear` | Xyce startup, continuation and weighted convergence. Transient relative tolerance 0.01, absolute tolerance 1e-6, update tolerance 0.33, RHS tolerance 0.01. | Native recovery and convergence. Transient defaults inherit voltage tolerances, update tolerance 1 and current absolute tolerance for RHS. |
| `native-timestep` | Point-global LTE at 1e-3 relative and 1e-6 absolute, TRTOL 1, OneStep breakpoint and startup logic. A TrapGear request uses trapezoidal integration. | Predictor-local LTE with voltage tolerances, TRTOL 2, native step controller and breakpoint landing. TrapGear may switch methods. |
| `native-periodic` | Xyce harmonic-balance initialization and periodic residual checks. | Native periodic initialization, residual and variational policy. |

Both arms use the same Xyce source rules, model equations, constants, measurement requests, branch retention, transmission line interpolation and reference contracts. The runner requests 300.15 K, robust continuation, at least 1,200 DC iterations and 1e-4 voltage relative tolerance. Static transient helpers may select trapezoidal integration, authored methods or a reference grid. These are base settings. Individual deck options and analysis-specific controls still apply, including explicit backend requests. The switch names describe the requested algorithms. A deck may constrain the effective transient algorithms.

### Overrides from the circuit

Call `SimulationConfig::resolved_numerical_policy()` for the general policy and `resolved_transient_numerical_policy()` after resolving the deck for transient work. The following explicit controls take precedence over the relevant transient algorithm.

- Iteration-based error control (`ERROPTION=1`), a positive `MINTIMESTEPSBP`, non-default order or iteration limits, timestep reversal or disabling new breakpoint stepping select the OneStep controller. With `ERROPTION=1`, an omitted span limit means ten steps and an explicit zero disables that limit. The OneStep controller uses TRTOL 1.
- Explicit NONLIN-TRAN tolerances, NOX selection and near-convergence or small-update options select weighted transient convergence. This leaves the operating point and DC sweep algorithms unchanged.
- NONLIN-TRAN MAXSTEP is a hard iteration cap across algorithms. TIMEINT DELMAX and USEDEVICEMAX apply across controllers. An explicit USEDEVICEMAX=1 requests Xyce voltage-source ceilings.
- General RELTOL fills unspecified relative tolerances for local truncation error, Newton convergence and residuals. The Xyce runner pins its reference relative tolerances for TIMEINT and NONLIN-TRAN. Explicit analysis options take precedence. ABSTOL is a current limit in amperes. VNTOL, CHGTOL and the two weighted absolute tolerances remain separate.

An unchanged result in a single-axis trial can therefore mean that a deck requested the same algorithm in both runs. Check the resolved policy before using a pass as evidence that two algorithms agree.

A selected profile does not identify the backend ultimately used by a factorization, prove identical internal states in nonunique circuits, or report accepted and rejected step counts. The sample is biased toward historical failures and cannot qualify a new default. It also cannot establish HB or PSS fidelity without periodic workloads.
