# Comparing solver policies

Use [compare.py](compare.py) to isolate the effect of matrix, nonlinear,
timestep and periodic solver choices on 40 Xyce circuits. [xyce.tsv](xyce.tsv)
lists each input deck, the comparison to run and its timeout.

Run from the repository root with a new output directory. On Windows,
append `.exe` to the runner path.

```sh
cargo build --release --locked -j 2 -p rspice-conformance --bin rspice-xyce-case-runner
uv run --script tools/rspice-conformance/testdata/solver-policies/compare.py target/release/rspice-xyce-case-runner target/solver-trial --jobs 2
```

Each run writes a summary to `outcomes.tsv` and per-case details to
`results.jsonl`. A change in grid alignment is reported separately from a
numerical mismatch. A failed reference, skipped case, changed comparison or
runner error makes the trial inconclusive. Inspect candidate differences
even when the script exits successfully.

## Controlled settings

The two conformance case runners accept `--numerical-policy`. The default `reference` sets the Xyce or ngspice solver explicitly. Each single-axis trial keeps the other axes at their reference settings. `native` selects all four RSpice algorithms. Production callers can set `SimulationConfig::with_numerical_policy` before resolving deck and caller options. Production runs default to the native algorithms for every input profile. The CLI selects reference algorithms separately with `--solver-policy`.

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

A selected profile does not identify the backend ultimately used by a factorization, prove identical internal states in nonunique circuits, or report accepted and rejected step counts. The 40-deck sample is biased toward historical failures and cannot qualify a new default. It also cannot establish HB or PSS fidelity without periodic workloads.
