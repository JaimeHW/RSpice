# Core SPICE qualification, 25 December 2026

The numerical and performance results below apply to [d6da84d774](https://github.com/JaimeHW/RSpice/tree/d6da84d774f8bb8667a31cd48332de714dc476b9). Compare with the [original audit](../baseline/historical.json) at 4d3ea3b38f. See the [behavior changes and commands](../README.md) and [candidate build identity](identity.json).

This report covers the engine tests. Approval to ship depends on the [release rehearsal](https://github.com/JaimeHW/RSpice/actions/runs/51853755607) and a matching package revision. A later RF merge and build metadata changes reached [64b0a8c501](https://github.com/JaimeHW/RSpice/tree/64b0a8c5015badec7efab68a448b0d18f600857c). The Windows debug CLI passed the current and both historical replays and all 120 lean CLI checks there too. The performance figures and release executable hash belong to the earlier candidate.

## Numerical checks

* All [44 CLI cases](candidate.tsv) and 14 public API cases passed. The original audit reported 23 bad results on successful exits, one unexpected rejection, 15 passing cases and five observations. The replay now evaluates all five observations. Overflow and missing-source inputs require specific diagnostics.
* All 64 earlier public API cases, 75 earlier CLI checks, 52 additional circuits and six grids passed. The three Rust test binaries linked the optimized core library. The lean CLI and the audit CLI have different model inventories. The audit build linked 15 models and the lean build linked none. The hosted lean and full-catalog CLI checks both passed.
* All 113 vendored ngspice cases met their designated checks. The split was 63 direct comparisons, 23 scripted controls, 20 smoke tests, four measurement cases, two locked grids and one reference-unsolvable case.
* The default test profile passed 3,468 core unit tests, 131 matrix tests and integration suites covering 595 analyses, 775 device tests, 490 periodic tests, 178 source tests, 306 transient tests, 221 small-signal tests, 147 engine tests and eight contracts. Counts overlap with other checks and should be read by suite.
* All 69 mixed-signal hardening tests passed against the optimized library, including feedback, persisted pending events, cancellation and restart. The mixed corpus is checked separately for each build route.
* The startup regression prompted by a zero derivative at zero voltage passed all 18 combinations. Its control keeps a 10 fA source feeding 100 TΩ at 1 V. A separate inconsistent injection must fail. The original DC cancellation-poll budget is unchanged.

### Integrated circuits

| Circuit | Result |
| --- | --- |
| Double exponential into the audit RC | 0.991381 V at 1 ms against 0.991040 V analytically, 1,197 points for the automatic run. Delivered charge and peak met the 1% bounds. |
| Biased MOS amplifier with a quiet transistor and a 2 kΩ load at 27 °C | At 11 frequencies from 10 Hz through 1 MHz the maximum relative thermal noise error fell from 4.40% to 4 × 10⁻⁹. The largest complex voltage gain error was 8 × 10⁻⁹. |
| Two BSIM4 bins, 128 transistors with varying width and length | Family selection and explicit bin names yielded identical OP output, including −33.50954065 mA at the drain supply. These were synthetic model cards. |
| 12 V, 500 kHz switched buck with 4.7 µH and 2 µF | Both builds accepted 6,506 steps and rejected 1,802. The absolute charge imbalance was 5.70 × 10⁻⁷ of integrated absolute capacitor current. The output filter energy residual was 0.0210% of the energy delivered at the switch node. |
| 100-cycle 1 nF, 1 mH tank | All runs had 100 downward zero crossings. The default phase error fell from 4.56035 to 0.083814 rad. The final voltage improved from −0.151449 to 0.996452 V. Maximum relative energy error was 0.00753%. |
| Same tank with `.options reltol=1e-6 trtol=1` | 0.036161 rad maximum phase error, 0.999346 V endpoint and 0.000149% maximum relative energy error. The tighter settings took 25,951 points in both builds. |

The LC improvement costs more integration work. The default run went from 2,124 to 15,706 points and from 15.0 to 105.8 ms of transient solver time. The RC control held at 1,072 accepted steps and three rejections. The converter and RC medians were 97.8 and 4.31 ms before, 91.1 and 4.16 ms after. These times use five processes and exclude startup and export. They describe these fixtures on one busy Windows host.

## Paired performance results

The [baseline](baseline-paired.tsv) and [candidate](candidate-paired.tsv) use the same optimized Cargo build command and Windows x64 target. Each configuration had a warm-up and seven timed fresh processes per executable. The runs alternated executable order for each circuit, reversed circuit order between passes and checked every emitted answer. Timings below include process startup and CSV export. The [individual trials](trials.tsv) include trial zero for warm-up. Other compiles were active and some trials had long delays. Use the medians for these examples and remeasure on an idle host for capacity planning.

| Workload | Baseline | Candidate | Interpretation |
| --- | ---: | ---: | --- |
| 4,096-node capacitive chain | 369.48 ms | 85.81 ms | Peak working set growth from 512 nodes fell from 146.58 to 20.57 MiB, an 86% reduction. |
| Saved 2,001-point DC ladder | 1,384.11 ms | 99.86 ms | Peak growth from one point fell from 86.32 to 0.61 MiB. The full-result API still retains its full data. |
| 7,200 diodes, frequent model first or last | 176.53 / 333.13 ms | 128.53 / 123.73 ms | Slower-to-faster median ratio fell from 1.89 to 1.04. Both orders produced the same current. |
| One-cycle sine burst | 40,562 points | 1,071 points | The continuous control kept 40,559 points. Burst work was 2.64% of the control by output point count. |

These measurements are specific to the selected circuits. They do not establish feature coverage, broad simulator speed rankings or parity with another simulator.
