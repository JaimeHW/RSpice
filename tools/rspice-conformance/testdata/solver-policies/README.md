# Solver qualification for circuits with Xyce references

This trial replays the 40 decks from the 2026-12-24 dialect audit that regressed under an earlier solver substitution. [xyce.tsv](xyce.tsv) freezes their paths, contract names and original 29 s or 90 s budgets. A green row establishes agreement under that contract only. Some contracts compare relations, some use published samples and some replay a reference grid.

## Reproduce

Build once in the workspace root. Run the script with the path to that release executable and a new output directory. On Windows append `.exe` to the executable path.

```sh
cargo build --release --locked -j 2 -p rspice-conformance --bin rspice-xyce-case-runner
uv run --script tools/rspice-conformance/testdata/solver-policies/compare.py target/release/rspice-xyce-case-runner trial --jobs 2
```

The script launches a fresh child for each deck and policy. It keeps one executable, corpus, comparison tolerances, run budget and model directory for all six invocations. It rejects environment overrides of the backend or pivot thresholds. The hard process timeout includes one additional second to publish the result. `results.jsonl` includes each case result, mismatch details, grid alignment, child exit status, elapsed time and memory samples. Peak memory uses Windows peak working set when available and sampled RSS elsewhere. The 25 ms polling interval can miss short-lived processes. These measurements cover concurrent processes and are unsuitable for speed comparisons.

`outcomes.tsv` records `pass`, numeric `mismatch`, `error` without a mismatch row, or `timeout`. A successful comparison that changes between index alignment and interpolation is marked `alignment-change`. A changed contract, skip, runner failure or failed reference makes the run inconclusive. Candidate failures do not change any test expectation.

## Controlled settings

The two conformance case runners accept `--numerical-policy`. The default `reference` sets the Xyce or ngspice solver explicitly. Each single-axis trial keeps the other axes at their reference settings. `native` selects all four RSpice algorithms. Production callers can set `SimulationConfig::with_numerical_policy` before resolving deck and caller options. Production runs default to the native algorithms for every input profile. The CLI selects reference algorithms separately with `--solver-policy`.

| Switch value | Xyce reference | RSpice candidate |
| --- | --- | --- |
| `native-matrix` | KLU with fresh pivots, row-CRS orientation, scaling disabled and backend-faithful errors. Scalar matrices use reciprocal arithmetic. | Auto, reuse pivot sequence, native orientation, adaptive scaling for extreme rows and enhanced recovery. |
| `native-nonlinear` | Xyce startup, continuation and weighted convergence. Transient relative tolerance 0.01, absolute tolerance 1e-6, update tolerance 0.33, RHS tolerance 0.01. | Native recovery and convergence. Transient defaults inherit voltage tolerances, update tolerance 1 and current absolute tolerance for RHS. |
| `native-timestep` | Point-global LTE at 1e-3 relative and 1e-6 absolute, TRTOL 1, OneStep breakpoint and startup logic. A TrapGear request uses trapezoidal integration. | Predictor-local LTE with voltage tolerances, TRTOL 2, native step controller and breakpoint landing. TrapGear may switch methods. |
| `native-periodic` | Xyce harmonic-balance initialization and periodic residual checks. | Native periodic initialization, residual and variational policy. |

Both arms use the same Xyce source rules, model equations, constants, measurement requests, branch retention, transmission line interpolation and reference contracts. The runner requests 300.15 K, robust continuation, at least 1,200 DC iterations and 1e-4 voltage relative tolerance. Static transient helpers may select trapezoidal integration, authored methods or a reference grid. These are base settings. Individual deck options and analysis-specific controls still apply, including explicit backend requests. The switch names describe the requested algorithms. A deck may constrain the effective transient algorithms.

### Effective controls after the initial trial

Call `SimulationConfig::resolved_numerical_policy()` for the general policy and `resolved_transient_numerical_policy()` after resolving the deck for transient work. The following explicit controls take precedence over the relevant transient algorithm.

- Iteration-based error control (`ERROPTION=1`), a positive `MINTIMESTEPSBP`, non-default order or iteration limits, timestep reversal or disabling new breakpoint stepping select the OneStep controller. With `ERROPTION=1`, an omitted span limit means ten steps and an explicit zero disables that limit. The OneStep controller uses TRTOL 1.
- Explicit NONLIN-TRAN tolerances, NOX selection and near-convergence or small-update options select weighted transient convergence. This leaves the operating point and DC sweep algorithms unchanged.
- NONLIN-TRAN MAXSTEP is a hard iteration cap across algorithms. TIMEINT DELMAX and USEDEVICEMAX apply across controllers. An explicit USEDEVICEMAX=1 requests Xyce voltage-source ceilings.
- General RELTOL fills unspecified relative tolerances for local truncation error, Newton convergence and residuals. The Xyce runner pins its reference relative tolerances for TIMEINT and NONLIN-TRAN. Explicit analysis options take precedence. ABSTOL is a current limit in amperes. VNTOL, CHGTOL and the two weighted absolute tolerances remain separate.

An unchanged result in a single-axis trial can therefore mean that a deck requested the same algorithm in both runs. Check the resolved policy before using a pass as evidence that two algorithms agree.

A selected profile does not identify the backend ultimately used by a factorization, prove identical internal states in nonunique circuits, or report accepted and rejected step counts. The 40-deck sample is biased toward historical failures and cannot qualify a new default. It also cannot establish HB or PSS fidelity without periodic workloads.

## Initial trial, 2026-12-24

[Per-deck outcomes](outcomes.tsv) come from the solver branch at `68d7c5d8a6`, based on `33fa42361a`, with the script at `c0ebf1d9ca`. The build used rustc 1.95.0, x86_64-pc-windows-msvc, default conformance features and two concurrent children. The runner SHA-256 was `34fea0738a88283fe2e214283f64c692b54d77fa81ae9bb79dfc9a824fe663de`. This snapshot predates follow-up control handling, periodic fixes and constants changes. Rerun before drawing conclusions about a later build.

| Policy | Passed | Numeric mismatch | Error | Contract | Timeout |
| --- | ---: | ---: | ---: | ---: | ---: |
| Reference | 40 | 0 | 0 | 0 | 0 |
| Native matrix | 40 | 0 | 0 | 0 | 0 |
| Native nonlinear | 27 | 5 | 4 | 3 | 1 |
| Native timestep | 17 | 15 | 5 | 3 | 0 |
| Native periodic | 40 | 0 | 0 | 0 | 0 |
| All native | 8 | 18 | 9 | 5 | 0 |

All eleven contract flags were `upstream_exclusion_promotion_mismatch`. The harness refuses to promote an excluded reference when its independently qualified numerical check fails. These are failures, and trigger the script's nonzero exit. A wrapper can report numeric differences as an error without returning structured mismatch rows.

- Native nonlinear alone timed out on `dcSweepNoGminScaling.cir` at 90 s. All-native passed that deck. The interaction with matrix policy merits a sweep-point trace. Native nonlinear alone also changed all five precision cases, including a 16.7 nV difference on BUG_159.
- Native timestep lost the implicit ten steps between breakpoints requested by ERROPTION=1 in all three BUG_986 cases. Those are control resolution failures. Standalone timestep changes also exposed differences in the two continuous measurements and magnetic histories.
- With the voltage-source current retention rule unchanged, `TIA/GEAR/circuit3.cir` passed every trial. The periodic-only pass count is a negative control here. These decks do not directly exercise HB or PSS.
- Matrix policy alone retained all 40 contracts. The combined trial measures vendor agreement. It cannot establish the accuracy of the native solver on its own.

### RSpice library tests with the candidate default

A separate local probe at `c0ebf1d9ca` set `SimulationConfig::default().numerical_policy` to `Some(NumericalPolicy::NATIVE)` and changed the absent-policy fallback to `NumericalPolicy::NATIVE`. The debug `rspice-core --lib` suite passed 3,399 tests and failed 31 with zero skipped. Failures covered 13 transient tests, eight nonlinear solver tests, five PSS tests, three settings tests, one DC test and one HB test. One transient test checks whether the old profiles produce different RC grids. Several other tests check a particular solver's behavior. Those require explicit reference settings before interpreting the remaining failures as accuracy regressions.

The probe was reverted. Its counts predate the control changes above. The 3,435 tests passing at `4e438acd74` used the existing production defaults.
