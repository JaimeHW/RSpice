# Advanced and RF repair results

**All 46 targeted regression checks pass.** The [original release](results.txt) passed 24 of 44 and failed 20. The [repaired release](evidence/replay.txt) passes those 44 plus the shunt-noise and published PSTB examples. The native code, tests and command-line output changed. No GUI files are part of the RF changes.

**Decision.** The repaired workflows are suitable for engineering evaluation. The strongest external evidence is for signed mixer transfers and JFET waveforms. No general claim of SpectreRF parity follows from these tests.

## Tested revisions

* Baseline [4d3ea3b38f](https://github.com/JaimeHW/RSpice/tree/4d3ea3b38f40013a80b2f209f0773f554d704e45) and RF release [2a94d103a3](https://github.com/JaimeHW/RSpice/tree/2a94d103a36e837af8ab342653b369a6e1013941) used the same Windows x64 release build configuration. The [paired samples](evidence/paired.json) record executable hashes. The release comparisons below use those binaries. The candidate had the final RF solver changes, including the large coupled PSS fallback.
* A [second replay](evidence/replay-verilog-merge.txt) passed on the debug CLI at `8a9d91b30b` after merging the incoming Verilog and mixed-signal changes. The next merge brought in a DC startup fix for a storage node with zero tangent conductance. That case failed reproducibly before the fix and passed afterward without changing the test.
* The five release integration suites passed on [f1b5f4876b](https://github.com/JaimeHW/RSpice/tree/f1b5f4876b6a4e6ec426a8954f74521c0057529d) including the DC fix. On the same source tree, [the final debug CLI](evidence/replay-integrated.txt) at `8d2894d8b0` repeated the 55 CLI tests, the 46-case replay, the 14 LTspice mixer comparisons and the two native JIT fixtures. Its 46 reported values and its complete mixer and JIT numerical reports agreed with the RF release. The RF CLI, solver suite and feature checks were built at successive integration points. Rebuilding all feature permutations together on one frozen tree remains an open release gate.

[Local suite summaries](evidence/suites.txt) count each test once per selected suite. The library run first skipped two live ngspice checks. Both then passed explicitly with the installed ngspice-46 console executable.

| Test group | Passed | Coverage |
| --- | ---: | --- |
| Optimized integration tests | 2,249 | 598 analyses, 775 devices, 147 engine, 506 periodic, 223 small signal |
| Core family | 6,352 | 6,350 default library tests and two live BSIM3/BSIM4 DC and charge checks |
| Runtime and generated Verilog-A | 99 | 79 runtime tests and 20 generated cases. The nightly all-model test requires a different feature set and was skipped. |
| Selected CLI | 55 | Advanced outputs, cancellation, control, noise, periodic and quasiperiodic analyses, HDF5 and port noise |
| Selected consumer tests | 154 | 24 conformance, 48 results and 82 simulation tests, including worker transport |
| Harness and CI configuration | 39 | Five replay mutation tests and 34 local CI configuration tests |

## Numerical results

| Workflow | Independent or analytical check | Result |
| --- | --- | --- |
| Ideal mixers | [LTspice transient projection](evidence/lt_conversion.json), two step sizes, 14 comparisons | Largest signed complex difference 1.49e-10. LTspice changed at most 1.10e-8 under refinement. The four-stage central path is 0.375. The false second sideband vanishes on both initial grids. |
| Inverse JFET | [LTspice 26.1.1](evidence/lt_reference.json), 12 combinations of orientation, bias and temperature | Largest DC difference 21.82 pA and H1 difference 14.69 pA. HB at 27 °C, shooting at −40 and 125 °C. |
| Linear and periodic stability | [Four sparse and dense sweeps](evidence/replay.txt) of an analytic feedback loop | Maximum phase margin error below 0.00017°. Maximum unity crossing frequency error below 0.006 Hz. |
| Thermal and oscillator noise | [Matched lossy line and oscillator controls](evidence/replay.txt) | RG voltage PSD 4.1440179735e-19 V²/Hz. Both independent oscillator power doublings raised phase noise by 3.01030 dB at 1 kHz. |
| Loaded amplifier | [Measured input shunt on an ideal amplifier](evidence/loaded_amp.json) at four corners of 101 frequencies each | Worst complex S error 1.89e-10. Worst matched factor error 2.06e-9. Absolute short-circuit PSDs and cross terms were checked separately. |
| Ring oscillators | [Analytical and transient references](evidence/ring.json), four runs | Maximum relative frequency error 8.05e-7 against the exact law and 1.36e-5 against settled transients. Nine analytical phase-noise values agreed within 0.000025 dB. |
| Two-tone PA and AM envelope | [Four corners for each](evidence/modulation.json), 304 HB bins and 49 signed QPSS tuples per corner | Maximum spectral difference 5.67e-16 V. Halving the maximum envelope step from 5 to 2.5 ns reduced worst peak error from 33.8 to 9.16 µV. Both fine-step sidebands were within 1.69 µV. |
| Switched capacitor | [C11](evidence/sampler.json), Verilog PSS plus analog-clock PAC and PNoise | Verilog PSS held 0.5 V. Across the three analog corners gain and noise errors were below 7e-5 and 1e-6 relative. The two discrete-state small-signal requests return explicit unsupported diagnostics. |
| Runtime Verilog-A | [Native JIT](evidence/veriloga.json), one and 32 instances | Maximum HB error 2.29e-16 V, PXF error 3.38e-16 and relative PSD error 1.34e-15 including individual contributors. |
| RC scaling | [Eight systems](evidence/fanout.json) with 64 to 512 states | Identical baseline and candidate node samples. Every mode retained. Relative decay-rate change below 5.47e-12. Against continuous equations, worst voltage error 0.147 mV and worst relative decay-rate error 0.0129%. |

The integration suites also exercise a Gilbert mixer with direct and Krylov solves, LC oscillator phase diffusion, delayed lines, unsupported configurations, cancellation, constrained resources, and saved-result round trips. The acceptance tests include both signed components and controls near zero. A passing analytical check establishes the particular transfer, waveform or noise law exercised by that fixture.

## Throughput and memory

[All 27 workloads](TIMINGS.md) completed three times per executable, 162 launches with zero process failures. The measurements include process startup and export on an i7-14700K running Windows 11. Other build jobs were active. The small sample count makes p95 descriptive. These are local workload measurements.

| Median wall time | Baseline | RF build | Ratio |
| --- | ---: | ---: | ---: |
| Scalar PXF, 101 offsets | 834 ms | 90 ms | 9.28× |
| Stability, 2,001 points with repeated crossings | 3,154 ms | 62 ms | 50.52× |
| Independent 512-state PSS | 2,330 ms | 849 ms | 2.74× |
| Coupled 512-state PSS | 3,310 ms | 3,250 ms | 1.02× |
| Native JIT RC, 32 instances, HB + PXF + PNoise | 1,070 ms | 201 ms | 5.34× |

The independent 512-state working set fell from 220.7 to 53.7 MiB. In a pilot the serial block path slowed the coupled 512-state case from 3.18 to 5.11 s. The final parallel fallback removed that regression. The JIT row measures the entire RF analysis. It does not isolate compiler time. All-source PXF was effectively unchanged. Three short cases (coupled128, fold1 and devices32) had slightly slower medians, at most 2.4 ms. Short noise and oscillator cases provide insufficient evidence for a general throughput gain. [Kernel measurements](kernel_measurements.md) show the 64-MOS residual dropping from 12,317 to 29 allocation calls and the Jacobian from 8,303 to 111 with identical fingerprints.

## What changed

| Area | Change and evidence |
| --- | --- |
| PAC and PXF | The solver drives the signed excitation even outside the published range. It tracks outgoing coupling per unknown, compares successive windows and retains solved bounds and the stopping reason. A carrier-limited result does not certify convergence. R05–R10 cover missing and multistep paths. R44 compares 101 offsets against the all-source calculation. |
| Shooting | A complex harmonic needs a grid strictly wider than twice its order. Shared clocks must agree. Uniform nested grids also check folded node-voltage components, and irregular grids check new extrema and delayed arrivals. Companion currents can contain one-sided differences. Prescribed winding ramps retain their outgoing voltage without refining an already resolved jump. R11–R12 and the public tests check both the false mixer term and the central response. |
| JFET and QPSS | The HB channel uses the acting source before cutoff and maps derivatives back to physical terminals. The modulated source projection computes the needed AM and FM components analytically. The JFET checks include reversed orientation and terminal interchange. |
| STB and PSTB | Extra circuit solves refine the crossing inside its bracket. Saved results retain those samples separately from the authored sweep. Reopening validates the samples and reconstructs the margin. Local interpolation caches the relevant neighbors. Periodic loop probes check both solutions for a path that can leave and then return to the requested band. |
| Noise | Dissipative lines contribute correlated thermal noise. Flat oscillator spectra use power averaging, while separable colored spectra use signed sidebands. Sampled delay and differential references honor the deck's ground policy. Native input referral uses measured gain. Compatibility modes retain the documented divisor floor. |
| Ports | Enforced passivity applies at the evaluation frequency. Noise parameters are interpolated as input covariance. A pure shunt retains its S data, covariance and matched factor when a finite optimum does not exist. Invalid covariance remains an error. |
| Performance | Scalar PXF uses a signed adjoint drive. Independent affine PSS charge rows share one tangent. Large coupled systems can use parallel unit-scale columns when at least eight workers are available. Oscillator noise uses a transposed network solve per physical phase. White folding visits supported diagonals. DISTO reuses F2 and 2F2 within a sweep. HB uses bounded local stamp storage. |

### Reading saved results and updating consumers

New analysis documents use version 29. Version 28 remains readable with its original provenance. Missing evidence in an older document cannot establish a resolved margin or conversion span. Rust consumers constructing results directly should review the new fields before updating.

* Use `conversion_solve` for the internal sideband limits, carrier harmonics, window count and stopping reason. An absent record is distinct from `Converged`. Inspect `margin_refinement` separately from sweep points and preserve `loop_transmission` when exporting stability results.
* Check `input_referral_available()` before reading a referred noise value. At a null with output noise, the stored scalar placeholder is not a physical zero. `input_gain_magnitude` carries physical gain. `input_referral_capped()` identifies a compatibility floor. An invalid input point prevents publication of an incomplete input integral.
* Check `has_finite_optimum()`. The port-noise document can omit minimum factor and optimum reflection and supply `InfiniteSourceConductance`. The zero-forward-gain case remains undefined. The Rust N-port parameter representation now holds input covariances and `noise_factors` returns a result that callers must handle.

### Remaining qualification work

The tracker marks 27 outcomes verified against the recorded checks, including the 12 numerical findings and both gaps. Six broader items remain in progress.

| Item | What remains |
| --- | --- |
| B02 | The CLI manifest enforces all 46 cases. Additional Rust API tests live in their owning suites. A second full ID-by-ID API harness has not been built. |
| B03 | Timing, working sets, allocation counts, crossing work and fixed-frequency solve counts are recorded. Factorization and right-hand-side counters are not available for every workload. |
| P04 | Profile the dense history on stiff oscillators and compare a checkpointed backward adjoint against the current transposed solves before enabling it. |
| Q01 and Q02 | Repeat every profile on one frozen revision, including the all-model nightly build, serial versus parallel equivalence and the full resource and cancellation matrix. |
| Q03 | Run extracted transistor circuits and matched production PDK corners. Vendor comparisons require access to the same models and simulator configurations. |

## Scope of the decision

These tests support engineering evaluation of the listed workflows. General SpectreRF competitiveness and signoff accuracy remain unverified. There is no matched SpectreRF run, foundry device set, extracted design or comparative convergence study in this evidence. A measured one-port on an ideal amplifier exercises measured data handling. It cannot validate a transistor LNA. The ring and PA fixtures exercise synthetic device laws. Use the same models, biases, impedances, stabilization, phase conventions and integration bands before comparing simulators.

The oscillator implementation still stores dense transition history. A checkpointed backward adjoint remains future work. Nonseparable low-frequency model expressions and correlated BSIM4 source pairs retain approximations. Verilog-clocked sampled PAC and PNoise still require a periodic linearization of the discrete scheduler. The analog-clock tests do not cover that implementation. HB at off-nominal JFET temperature remains outside the validated model subset. A finite carrier and adjacent grids cannot rule out every possible alias in an arbitrary behavioral expression.

The [work tracker](WORK_ITEMS.tsv) links each outcome to its primary commit. The [regression tracker](REGRESSIONS.tsv) preserves the original observations. See the [qualification guide](QUALIFICATION.md) for rerun commands, physical units and tolerances.
