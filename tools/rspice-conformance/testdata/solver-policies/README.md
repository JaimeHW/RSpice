# Solver qualification for circuits with Xyce references

The [latest release results](#release-verification-of-the-shared-core-correction) include a breakdown of the remaining differences.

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

The two conformance case runners accept `--numerical-policy`. The default `reference` sets the Xyce or ngspice solver explicitly. Each single-axis trial keeps the other axes at their reference settings. `native` selects all four RSpice algorithms. Production callers can set `SimulationConfig::with_numerical_policy` before resolving deck and caller options. Production runs default to the native algorithms for every input profile. The CLI selects reference algorithms separately with `--solver-policy`. The first two historical snapshots predate the default change and both arms specify their solver settings explicitly.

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

The probe was reverted. Its counts predate the control changes above. The 3,435 tests passing at `4e438acd74` used the defaults in effect before the migration.

## Repeat after the control fixes, 2026-12-24

The [second release matrix](outcomes-after-controls.tsv) used the production sources at `8538a89bb1`, the same script, decks, contracts, time limits, two concurrent children and build profile as the initial trial. The rebuild used `-j 1`. Its runner SHA-256 was `474d17094def5b1622da9de4789e7d87d0fe518554d87aef47d5f0e892877e64`. This snapshot predates the separate transformer and PSS timepoint corrections.

| Requested policy | Passed before | Passed after | Numeric mismatch | Error | Contract | Timeout |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Reference | 40 | 40 | 0 | 0 | 0 | 0 |
| Native matrix | 40 | 40 | 0 | 0 | 0 | 0 |
| Native nonlinear | 27 | 27 | 5 | 4 | 3 | 1 |
| Native timestep | 17 | 20 | 15 | 4 | 1 | 0 |
| Native periodic | 40 | 40 | 0 | 0 | 0 | 0 |
| All native | 8 | 11 | 18 | 8 | 3 | 0 |

In both tables the 27 native nonlinear passes include two `alignment-change` entries. The runner interpolated `gnd_subckt.cir` and `subckt_a4_ends_warning.cir` where the reference matched the output grid by index. The other 25 passed with the same alignment as the reference.

Six outcomes changed. The BUG_986 parent and both workers passed under the native-timestep and all-native requests. They exercise explicit `ERROPTION=1`, which now selects the compatible timestep controller and its implicit ten-step span limit. These three decks test one family of controls. They provide no evidence of a change in the unconstrained native integrator's accuracy. All other classifications, reported mismatch rows and grid alignment fields were unchanged. Seven upstream exclusion promotion failures still make the script exit nonzero. The mixed-policy `dcSweepNoGminScaling.cir` run again reached its 90 s deadline.

## Physical check for BUG_518

The original `BUG_518_SON/bug518.cir` drives two center-tapped transformers from a 14 V, 120 Hz sine. The native operating point failed at zero source scale. The ideal primary windings in parallel with a zero-volt source leave the DC current split underdetermined. A separate run with UIC bypassed that failure, then the trapezoidal solve exhausted its retries near a reversal. The two fixes are independent.

- `fc8e6068c8` allows the existing transient startup solver to seed redundant winding currents for a Core under native convergence. The regression checks that an unrelated winding fed by 5 V through 100 Ω retains its 50 mA bias.
- `f9b76063c2` retains one flux equation in the shared Level 1 Core companion when the independent magnetization equation is absent. The remaining winding rows enforce the ideal voltage ratio. Evaluating one rounded flux difference per winding had amplified error as the step shrank.

For an independent check, let `e = n × Vprimary` for each secondary half. Here `n = 10` for the Core and `n = sqrt(399)` for the linear transformer. From top to bottom the load resistances are 100 Ω, 100 Ω and 1 Ω. The two winding drops and terminal KCL imply a top voltage of `(2 − 3/102) × e` and a tap voltage of `(1 − 3/102) × e`. At `3c9e8b2011`, a direct native debug run through 20 ms with a 0.4 ms ceiling produced 406 samples. The worst absolute voltage errors at those samples were below 5.7e−14 V on the Core terminals and 1.2e−12 V on the linear control. These checks constrain the secondary voltages only. They do not establish the accuracy of every internal magnetic state.

Separately, a debug case runner built with `--no-default-features --features circuit-suites` at `3c9e8b2011` passed the unmodified `static_prn_tran` contract with zero mismatches under `reference`, `native`, `native-nonlinear` and `native-timestep`. All four comparisons used interpolation. These later probes are separate from the release matrices.

## Physical check for diode recovery on coupled lines

The `ltra_model_validation` integration test drives two lossy lines
into a diode with stored charge. With charge-only timestep control, the
terminal voltage continued alternating long after the charge was depleted.
The native solution with a 100 ps ceiling missed the 7.3 ns sample by
82 mV. After 7.6 ns the peak deviation from 2.709 V was 566 mV.
Switching to Gear suppressed the oscillation. The native trapezoidal
fix keeps voltage error control active in circuits with a transmission
line and a diode that stores charge. Static clamps keep the line’s
step control. The original `LTRA/ltra2.cir` and the reduced clamp
test cover the returning reflection at 2.33 ns.

The same CLI deck under Xyce input rules gave the following results
after the fix. Voltages at 7.0 and 7.3 ns use linear interpolation.
The final column uses all accepted points from 7.6 through 9 ns.

| Maximum step | Samples | V at 7.0 ns | V at 7.3 ns | Peak deviation from 2.709 V |
| ---: | ---: | ---: | ---: | ---: |
| 100 ps | 390 | 3.109742 | 3.408616 | 1.597 mV |
| 30 ps | 538 | 3.110045 | 3.408395 | 1.596 mV |
| 10 ps | 1,083 | 3.110011 | 3.408648 | 1.596 mV |
| 5 ps | 1,965 | 3.110014 | 3.408844 | 1.596 mV |

The LTspice 26.1.1 observations in the fixture are 3.1097 V and
3.3966 V. All four runs meet the original 10 mV and 20 mV limits
respectively. The remaining difference near recovery is about 12 mV.
The larger sample count is the cost of resolving the transition.

## Physical check for continuous measurements

`MEASURE_CONT/FindWhenTestTran.cir` and `MEASURE_CONT/DerivTestTran.cir`
report different live values on the vendor's grid in both release trials.
The live signal holds its previous value until a sample brackets the next
event. A pointwise comparison of two such traces can therefore disagree
even if the interpolated crossing times are identical.

The CLI integration test
`continuous_crossings_follow_the_signal_on_each_accepted_grid`
replays the original decks with native stepping, first at the default
ceiling and then at 3.3 µs. For each accepted row it checks the live
measurement against the piecewise linear input. It separately checks
the exact event sequence in the run summary, including all four values.
The original negative controls in both decks still fail verification,
as intended.

| Deck | Crossings of 0.2 V, ms | Expected derivative, V/s |
| --- | --- | --- |
| FindWhenTestTran | 0.625, 4, 6.25, 8.75 | Not requested |
| DerivTestTran | 0.625, 4, 6.2, 8.7 | 160, −200, 500/3, −2000/13 |

These independent tests leave the PRN comparisons and their thresholds
unchanged. They establish event timing and reporting on the tested
grids. Other waveform differences in the release trial remain open.

## What changes when the physical constants change

A separate release replay at `c4edef9469` used the same cases, budgets
and script. The runner SHA-256 was
`646dbf338b91c0eb596bf0f93713f28c3c970e4d0250f7f55b5ea9a0a503e528`.
The native request passed 12 cases. The reference request passed 34.
Both now pass the transformer and static-clamp decks. Six historical
comparisons in the reference arm changed after adopting SI constants.
A policy switch cannot restore a simulator's historical constants.

For an independent diagnostic, equate `kT/q` by multiplying each
absolute temperature in kelvin by
`(1.3806226e-23 / 1.6021918e-19) / (1.380649e-23 / 1.602176634e-19)`.
Scale temperature differences by the same factor. This gives
26.991419598676316 °C for a measurement archived at 27 °C.
These diagnostic runs used temporary copies and the explicit Xyce
numerical policy. All original comparisons still run unmodified.

| Observable | Xyce 7.10 archive | SI at authored temperature | SI at matched thermal voltage |
| --- | ---: | ---: | ---: |
| BUG_159 I(VMON1), µA | 29.7019499 | 29.70188924 | 29.70194994 |
| NPN first temperature, maximum-bias I(VMON1), µA | 29.6613536 | 29.66129511 | 29.66135362 |
| PNP first temperature, maximum-bias I(VMON1), µA | 20.4352027 | 20.43514973 | 20.43520265 |
| DerivTestNoise second step, maximum AC gain | 4.922994 | 4.92294451 | 4.92299388 |

The NPN and PNP pairs each have two entries in the suite. On the
unmodified decks the absolute temperature and offset forms gave identical
sweeps across 39 NPN points and 90 PNP points, both with native defaults
and with the explicit Xyce solver. The BUG_159 pair also agreed exactly
with TNOM explicitly set to 27 °C or omitted. Matching the thermal
voltage is a diagnostic for these equations. Changing the experiment's
temperature can affect other model terms, so the reader never applies
this adjustment automatically.

## MOS multiplicity under refinement

The original BUG_372 parallel and `M=2` inverter pairs produced all 19
output transitions on the native CLI. The largest differences in
crossing time at 2.5 V were 18.21 ps for level 2 and 3.62 ps for level 3.
Only the level-3 `M=2` deck explicitly requests `NEWLTE=1`. Reducing
the maximum step alone to 2 ns did not consistently improve agreement.

For the following separate tests, the two copies used the same
`.options TIMEINT RELTOL` and `--reltol`, omitted NEWLTE, and used
`--voltage-abstol 1e-9 --abstol 1e-14`. Times were interpolated on
each run's own grid.

| Relative tolerance | Largest level-2 shift | Largest level-3 shift |
| ---: | ---: | ---: |
| 1e−5 | 1.275 ps | 1.191 ps |
| 1e−6 | 0.108 ps | 0.135 ps |
| 1e−7 | 0.0146 ps | 0.0198 ps |

These checks show convergence of the output timing. They leave the
original input-voltage comparisons open. At the tightest setting the
two level-2 runs needed 16,674 and 17,209 samples respectively, up
from 2,946 and 3,043 on the original decks.

## Digital edge order across timesteps

In `DIGITAL/tff_unit_test.cir`, the last rising clock crosses 1.8 V
at 2012 ns. The falling T input crosses 1 V at 2013⅓ ns. Taking T
from the end of the step loses a toggle if the same step contains
both events. RSpice now samples T at the clock crossing and starts
the 20 ns delay there. Unit tests also cover the opposite ordering
and coincident edges.

The following checks count Q transitions through 1.5 V in both
directions. Times use linear interpolation. The comparison with
Xyce 7.10 used private copies with only the maximum timestep changed.

| Run | Transitions | Last rising edge | End state |
| --- | ---: | ---: | --- |
| Xyce 7.10 default | 5 | 1634.60 ns | Low |
| Xyce 7.10 with 5, 2, 1, 0.5 or 0.2 ns ceilings | 6 | 2035.934–2035.937 ns | High |
| Native RSpice | 6 | 2034.590 ns | High |
| Native RSpice, 1 ns ceiling | 6 | 2034.601 ns | High |
| RSpice with Xyce solver settings | 6 | 2034.603 ns | High |

The two programs agree on the refined toggle count. The final edge
still differs by about 1.33 ns. The archived comparison keeps the
original five edges and fails. The CLI regression checks for six
transitions within the corresponding 5 ns output ramps.

For `dltch_preset_clear_test.cir`, the same three RSpice runs produced
18 transitions on Q and 20 on its companion output. The spread in
interpolated Q edge times was at most 8 ps. This check does not resolve
the pointwise output-voltage differences from the archive.

## Release comparison after the timing and model fixes

The [per-deck comparison](outcomes-current.tsv) used `83e5b29bc6`,
the same script and limits, a release build with `-j 8`, and two
concurrent children. The runner SHA-256 was
`a5cc7d0a1081062f33a64197626c8d634b172f9d47986e6af54c23f268732b8a`.

| Requested policy | Passed | Numeric mismatch | Error | Contract | Timeout |
| --- | ---: | ---: | ---: | ---: | ---: |
| Reference | 33 | 2 | 3 | 2 | 0 |
| Native matrix | 33 | 2 | 3 | 2 | 0 |
| Native nonlinear | 27 | 6 | 3 | 3 | 1 |
| Native timestep | 14 | 16 | 7 | 3 | 0 |
| Native periodic | 33 | 2 | 3 | 2 | 0 |
| All native | 12 | 18 | 7 | 3 | 0 |

The script exited nonzero. Six reference failures involve thermal
constants. The seventh is the flip-flop above. The same two subcircuit
cases still change alignment under the nonlinear-only request, which
also reaches the 90 s limit on `dcSweepNoGminScaling.cir`. The native
request passes that DC case. A wrapper error may describe a numeric
difference. Counts of errors cannot be read as counts of failed solves.

The frozen 40 cases were selected for prior problems. They cannot
estimate a general pass rate, and none tests periodic steady state or
harmonic balance directly. Important open comparisons include magnetic
history, memristor state, diode clipping, subcircuit transients, noise
and live measurement traces. Keep the original thresholds when
replaying them. Use independent physical checks to distinguish a
resolution error, a numerical failure and a reference-grid difference.

## Startup with an initial current on one shared winding

An adaptive run can encounter a startup failure that a locked grid bypasses.
On the default adaptive grid, `MINDUCTORS/NonLinInductor_ic.cir` used
to fail at its first interval even with a 1 µs step ceiling. The
estimated error approached 40 as the step approached zero.

The two windings have 200 and 100 turns and equal 1 kΩ loads. At
startup, the bias solve holds 50 mA in the primary and zero in the
secondary. Release the constraint with the drive initially zero.
The ideal voltage ratio and KCL require a current ratio of 2 to 1.
Conservation of 10 ampere-turns gives 40 mA and 20 mA at the right
limit. The 20% change in the primary is instantaneous. Squaring
that fraction and dividing by the 0.001 relative tolerance gives
the observed error of 40, regardless of the timestep.

At `93350858b0` the first-interval check follows the common
ampere-turns of the shared Core. The regression checks the initial
bias, the first accepted magnetic state, both KCL constraints and
the turns ratio through 25 ms. It also includes an independent
1 ns RL decay to verify that ordinary inductors retain their own
error control.

The table uses the debug CLI, Xyce source rules, native stepping and
the original decks. It reports RMS differences in primary current
from the corresponding run with a 1 µs ceiling, interpolated onto
25,000 uniform samples from 1 µs through 25 ms. The finer run gives
a numerical sensitivity check. It cannot validate the constitutive
law on its own.

| Deck | Default | 20 µs ceiling | 5 µs ceiling |
| --- | ---: | ---: | ---: |
| NonLinInductor | 1.696 µA | 1.625 µA | 0.989 µA |
| NonLinInductor_ic | 1.813 µA | 1.728 µA | 1.030 µA |

All eight native runs finished. The two default runs took 2,779
and 2,747 accepted samples respectively. At default settings without
the IC, the maximum winding ratio residual was below 40 pV and the
maximum KCL residual was below 3e−17 A.

## Other checks of the native solution

* On `USERS_GUIDE/DiodeClipper.cir`, the change in capacitor charge
  should equal the integral of V(4) / 5.6 kΩ. The worst absolute
  residual from trapezoidal quadrature on the default grid was below
  7e−21 C. Refining to 0.5 µs changed both clipping extrema by less
  than 2 µV. Diode model accuracy needs a separate check.
  The separate JUNCAP200 deck requires the generated model included
  in the conformance build.
* `gnd_subckt.cir` and `subckt_a4_ends_warning.cir` produced 19
  transitions through 2.5 V on the output in each run. Their first
  and last crossings agreed with one another at default settings,
  with 10 ns and 2 ns ceilings, and under the Xyce numerical policy.
  The last crossing shifted by about 11 ps between default and 2 ns.
* For `memristorPEM2.cir`, the measured device drop plus 50 Ω
  times the reported current differed from the sine source by up
  to 1.23 µV at default settings and 0.73 µV with a 2 µs ceiling.
  Instantaneous terminal power was nonnegative at all accepted
  points. The internal state and resistance still need independent
  validation.

## Release verification of the shared Core correction

At `93350858b0` the same command and budgets produced the same
[240 classifications](outcomes-current.tsv) as `83e5b29bc6`.
The final runner SHA-256 was
`ba7aea7c7b442a549afa8093b31140afc5b2275e28c997f148aee6a896bd4b8e`.
The script again exited nonzero. The only changes to recorded grid
alignment were on `NonLinInductor_ic.cir` under the native-timestep
and all-native requests. Both moved from index alignment to interpolation.
The six reported current differences in each were unchanged. Standard
adaptive CLI startup now succeeds independently of that comparison.

The 28 outstanding cases under the native request group as follows.
Each case appears once, even if multiple checks fail.

| Circuit family | Cases | Remaining question |
| --- | ---: | --- |
| Magnetic cores and coupled windings | 9 | Are the field history, loop area and reversals correct under refinement? |
| BJT temperature and nominal temperature | 5 | How much of the archive difference remains with matched equations and constants? |
| MOS multiplicity and inverter chains | 5 | Do edge timing and input currents converge at equal controls? |
| Digital latch and flip-flop | 2 | What timing and ramp behavior does each event imply? |
| Continuous measurements | 2 | Which reported samples bracket each interpolated crossing? |
| Diode clippers | 2 | How closely do the two distinct junction models reproduce the measured waveform? |
| Noise | 2 | Are the gain reference and device contributions consistent across frequency? |
| Memristor | 1 | Does the internal state follow the specified rate law? |

The original checks remain the criteria for reproducing these archived
outputs. Physical checks above establish narrower properties of the
native calculations.
