# RSpice advanced and RF analysis audit

The audit below describes the original revision. See the [repair results](VALIDATION.md) and [qualification guide](QUALIFICATION.md) for the updated simulator.

[Repair plan](REPAIR_PLAN.md) · [Work items](WORK_ITEMS.tsv) · [Regression checklist](REGRESSIONS.tsv)

**Revision** `4d3ea3b38f40013a80b2f209f0773f554d704e45` on `origin/main` · Windows x64 · release profile

**Recommendation** — Keep the RF analyses available for engineering evaluation. Defer claims of general SpectreRF parity or signoff readiness. Several very small circuits return successful results that would change an engineering decision. Prioritize numerical correctness at the published outputs, including conversions, margins, noise and reported confidence.

The 12 findings below include 11 numerical or model-handling problems and one compatibility choice that conflicts with the native noise contract. Start with one-sided PAC, multi-stage frequency conversion, PSS sampling, reverse JFET conduction, stability margins and passive thermal noise. For a focused speed improvement, the existing PXF adjoint produced the same central transfer in about one fourteenth of the time on the diode case.

## Evidence and scope

- Reviewed the Rust periodic solvers, device evaluation, small-signal and noise paths, RF ports, stability post-processing and relevant CLI output. Tested independent analytical limits, circuit equivalences, grid changes and two different solver paths. The cases are intentionally adversarial. Their failure rate does not estimate how often a customer deck fails.
- **1,301** release integration tests passed across `analyses` (590), `periodic` (490) and `small_signal` (221), with the default core features. These include device, cancellation, retained-state and solver regression tests. Existing checks such as [Spectre statement equivalence](../crates/rspice-core/tests/periodic/spectre_network_statements.rs) compare input forms within RSpice. They do not establish agreement with a Cadence executable.
- [Independent replay](replay.py) · [CLI results](results.txt) · [Input decks and Touchstone data](decks/). **24 checks passed and 20 failed** across the targeted cases and benchmark equivalence check. The same defect can fail multiple checks. Positive controls include an RC pole at −1,000 rad/s, the AC sensitivity of a divider, both harmonics of a polynomial, ordinary resistor noise doubling, and the comparison decks below.
- This is a targeted source and numerical review. It does not qualify every device, PDK, generated Verilog-A model, digital schedule, GUI export, statistical study or extracted layout. No licensed Spectre solve or matched vendor speed test was performed. No simulator source was changed.

### Reproduce from the repository root

```text
cargo test --locked --release -p rspice-core --test analyses --test periodic --test small_signal --no-fail-fast -- --test-threads=4
cargo build --locked --release -p rspice-cli -p rspice-conformance
python RF_AUDIT/replay.py target/release/rspice.exe --bench --out target/rf-replay
```

The replay used a release CLI built alongside the conformance crate. The probes use native components. Use Python 3.10 or newer and a fresh output directory. On Linux or macOS use the executable without `.exe`. Without `--out` the runner uses a temporary directory. Without `--bench` it skips timings and the PXF path comparison. Exit code 1 means checks failed, 2 means the run was incomplete. A future explicit refusal of an unsupported case deserves manual review before changing its expected result. All probes use isolated CLI settings. Only the two delay decks select Xyce syntax. HB exports peak phasors, QPSS exports two-sided coefficients, and the script squares conventional noise amplitude densities before comparing them with periodic power densities.

## Findings in repair order

The first six findings are the highest priority. A reported number can be wrong by orders of magnitude, reverse a stability decision or create an entirely spurious signal. Each finding has its own minimal case. File links point to the implementation at the reviewed revision.

### 1. PAC can erase an entire one-sided response

[Upper sideband only](decks/pac11.cir) · [Include zero](decks/pac01.cir) · [Excitation selection](../crates/rspice-core/src/engine/hb/pac.rs#L321) · [Publication](../crates/rspice-core/src/engine/hb/pac.rs#L416)

The ideal mixer multiplies a unit small signal by a unit sine. The upper translated coefficient is **−j/2**. With `OUT=V(out) SIDEBANDMIN=1 SIDEBANDMAX=1` the CLI exports **zero**. Adding sideband zero to the request restores −j/2. The time-varying circuit did not change.

When an output is named, PAC drives only the requested conversion-matrix columns. It writes node and branch spectra only for excitation column zero. That column never runs here. Always include the physical excitation in the solve and track which spectra were initialized. Keep the requested output range separate. Cover negative-only windows, voltage and current sources, with and without `OUT`, and verify the complex samples in every export.

### 2. PAC and PXF truncate paths that leave the reported band and return

[Four cascaded multipliers](decks/chain.cir) · [Solve window](../crates/rspice-core/src/engine/hb/periodic_ac.rs#L408) · [Window bounds](../crates/rspice-core/src/engine/hb/periodic_ac.rs#L491) · [PXF contract](../crates/rspice-core/src/analysis/pac/config.rs#L341)

The central transfer is the mean of sin⁴, **3/8**. With the same nine-harmonic operating point, `MAXSIDEBAND=0` yields **1/4** in both analyses. At 1 both give 3/8. Each stage shifts by one, so one-step padding loses the paths 0 → ±1 → ±2 → ±1 → 0. This violates the stated independence of PXF accuracy from the reporting depth.

Widen the internal solve until requested complex coefficients stabilize within mixed absolute and relative tolerances, or use a demonstrably sufficient coupling closure. State the solved span and warn or refuse when the carrier cannot support the check. Test increasingly long chains, cancellation and feedback. One extra sideband happens to fix this deck only.

### 3. Shooting PSS can certify a grid that aliases into a false PXF path

[16 samples](decks/casmix16_2.cir) · [32 samples](decks/casmix32_2.cir) · [Coarse-grid acceptance](../crates/rspice-core/src/engine/pss.rs#L2934) · [Waveform comparison](../crates/rspice-core/src/engine/pss.rs#L3653)

A 1 kHz periodic circuit squares a 7 kHz sine on an intermediate node and multiplies an input by it. Its modulation contains only DC and 14 kHz. The correct 0 → +2 conversion is zero. RSpice converges and publishes **−0.25 V/V** at 16 points per period. At 32 points the magnitude is below 10⁻¹⁴. Sampling 14 cycles at 16 points folds them into two. The error survives into a downstream analysis.

The ordinary doubled-grid test compares shared times. The additional midpoint checks are restricted to the enriched-mesh path. Compare retained Fourier coefficients, extrema and intersample behavior against the finer solve before discarding it. A second edge case is that [configuration](../crates/rspice-core/src/analysis/pss/config.rs#L220) and [capacity](../crates/rspice-core/src/engine/pss.rs#L1398) allow N = 2H. At that boundary a uniform real record cannot recover both quadratures of harmonic H. Require N > 2H for a general complex coefficient. That bound alone will not prevent nonlinear aliasing.

### 4. Reverse JFET saturation disappears in HB and QPSS

[HB](decks/jhb.cir) · [Swapped terminals](decks/jflip.cir) · [Shooting](decks/jpss.cir) · [QPSS](decks/jqpss.cir) · [Channel law](../crates/rspice-core/src/analysis/harmonic_balance/solver/devices.rs#L1101)

The NJFET has Vd = −2 V, Vs = 0 V, Vg = −3 + 0.1 sin(ωt) V, VTO = −2 V and β = 1 mA/V². The acting source is the drain terminal. The drain supply current is approximately β(1 + 0.1 sin(ωt))². Both frequency-domain solvers report about **−0.11 pA DC instead of +1.005 mA**. HB also loses the **200 µA** fundamental. Swapping the symmetric device's terminals and solving the original orientation with shooting independently restore the DC value.

The VGS cutoff test precedes the inverse-mode branch and suppresses a valid positive VGD overdrive. Resolve polarity and the acting source first. Share the channel law with the time-domain evaluator where possible. Recheck current, Jacobian, channel noise, reversed PJFETs and continuity near the orientation boundary.

### 5. STB and PSTB report the wrong sign of phase margin

[Linear sweep](decks/one501.cir) · [Log sweep](decks/oneDec.cir) · [Periodic version](decks/pone501.cir) · [Core interpolation](../crates/rspice-core/src/analysis/stb.rs#L1146) · [Result interpolation](../crates/rspice-results/src/nyquist.rs#L829)

For T(f) = 2 / (1 + j f / 1000), the unity crossing is **1,732.05 Hz**, with **+120°** margin. A linear 501-point sweep from 1 Hz to 1,000,001 Hz reports **−150.42° at 1.106 Hz** in both STB and PSTB. Forty points per decade give the correct answer. The first linear bracket is wide, but all physical phases are between 0° and −90°. The implied phase at the reported crossing cannot be correct.

A six-point polynomial in log frequency overshoots on the uneven grid. Re-solve inside poorly resolved brackets, guard interpolation against unsupported extrema, and mark uncertain margins when additional data are unavailable. Share the implementation with the results layer. Preserve zero-gain breaks, phase unwrapping, and multiple-crossing selection. The error here is in the derived metrics. The loop samples and stable pole evidence remain useful.

### 6. A lossy transmission line contributes no equilibrium thermal noise

[RG line](decks/rg.cir) · [Exact T network](decks/rg_t.cir) · [Ordinary noise](decks/rgnoise.cir) · [Line capability](../crates/rspice-core/src/engine/periodic_capability.rs#L634) · [Periodic sources](../crates/rspice-core/src/engine/hb/pnoise/sources.rs#L369) · [Stationary sources](../crates/rspice-core/src/engine/noise.rs#L2461)

The matched RG line has Z₀ = 50 Ω and attenuation-length product 1. The exact equivalent has two 50 tanh(½) Ω series arms and a 50/sinh(1) Ω shunt. Both networks give 0.18393972 V peak at the load. At 300.15 K the total output PSD should be 4kT × 25 Ω = **4.14402 × 10⁻¹⁹ V²/Hz**. The line produces **2.35242 × 10⁻¹⁹**, **43.23% low**, in both NOISE and PNoise. Only source and load appear as contributors.

The RF capability marks line noise inapplicable. Add correlated noise from the dissipative part of the passive two-port at each physical frequency. Include an equilibrium test, a lossless limit and different source and line temperatures. Until implemented, explicitly identify incomplete noise results or refuse the affected calculation.

### 7. Oscillator PNoise loses a white source represented by a flat flicker law

[Baseline](decks/osc0.cir) · [Additional flat source](decks/osc1.cir) · [Doubled resistor temperature](decks/oscd.cir) · [Projection](../crates/rspice-core/src/engine/pss_noise.rs#L938) · [Integration](../crates/rspice-core/src/engine/pss_noise.rs#L1101) · [Classification](../crates/rspice-core/src/engine/pss_noise.rs#L1347)

A 1 kΩ resistor at 300.15 K has current PSD 1.6576071894 × 10⁻²³ A²/Hz. Adding this value as KF with AF = EF = 0 doubles the stationary noise power, verified by [noise0](decks/noise0.cir) and [noise1](decks/noise1.cir). At 1 kHz offset, oscillator phase noise stays at **−194.0444 dBc/Hz**. Doubling the resistor temperature instead gives **−191.0341 dBc/Hz**, the expected +3.0103 dB.

The classifier uses the source type alone. A flat spectrum takes the colored path, which squares the signed period average and permits cancellation. White noise requires the period average of squared projections. Route frequency-flat laws by their evaluated spectral behavior and handle the [zero-frequency special case](../crates/rspice-core/src/analysis/noise.rs#L1068) for EF = 0. Separately check folding of colored spectra with appreciable power near carrier harmonics. The probe here establishes the flat limit.

### 8. PNoise resolves a live reference as ground and rejects explicit zero elsewhere

[Xyce gnd](decks/delay_gnd.cir) · [Renamed vss](decks/delay_vss.cir) · [Explicit zero](decks/explicit_ref.cir) · [Sampled resolver](../crates/rspice-core/src/engine/hb/pnoise/sampled.rs#L277) · [Output resolver](../crates/rspice-core/src/engine/hb/pnoise.rs#L931)

Under Xyce without ground replacement, `gnd` is a driven node here. Renaming it to `vss` changes 1 kHz delay-noise PSD from 4.97 × 10⁻³⁶ to 1.26 × 10⁻³¹ s²/Hz, a **25,332-fold** change. The first resolver unconditionally aliases GND to zero. Conversely, a driven `OUT=V(out,0)` fails because the second resolver expects node 0 in the non-ground name list, while `OUT=V(out)` succeeds.

Use the elaborated [ground policy](../crates/rspice-core-netlist/src/netlist.rs#L1342) consistently for each leg of OUT and REFOUT. Add renaming, explicit/implicit ground and reference-polarity tests across dialects.

### 9. QPSS aliases ideal FM source energy into a retained carrier

[Low order with tolerance](decks/sffmtol.cir) · [Higher modulation order](decks/sffm16.cir) · [Source transform](../crates/rspice-core/src/engine/hb/quasi_periodic/sources/waveforms.rs#L208) · [Refinement](../crates/rspice-core/src/engine/hb/quasi_periodic/refine.rs#L23)

A unit SFFM source with modulation index 8 drives a resistor. At tuple (1,0), the two-sided coefficient is −j J₀(8)/2, independently computed by quadrature. The low-order grid returns **−j0.309358 V** against **−j0.0858254 V** with normalized residual zero. Increasing the second order to 16 gives the analytical value.

The source is sampled on the truncated circuit grid. Omitted modulation sidebands fold onto the carrier before Newton iteration. `HARMSTOL` intentionally refines only the first axis, so it cannot detect this error. Use analytical FM coefficients or independently converge the projection of known sources over every active axis. Distinguish discrete equation residual from spectral resolution in the result. Validate retained source coefficients even on a purely linear load.

### 10. Touchstone passivity enforcement allows gain between samples

[One-port deck](decks/pass.cir) · [Passive data](decks/passive.s1p) · [Builder](../crates/rspice-core/src/engine/builder/nport.rs#L325) · [Evaluation](../crates/rspice-core-devices/src/device/nport/data.rs#L226) · [Thermal noise](../crates/rspice-core-devices/src/device/nport/noise.rs#L38)

The input magnitudes are 0, 0.99, 0.99 and 0. With `interp=spline passivity=enforce`, |S11| at 2.5 GHz is **1.1385**, implying about **130% reflected power** for a passive one-port. There is no warning. Enforcement operates on the data knots. The interpolator only bounds the magnitude from below, while the thermal calculation clips singular values independently.

Check the **evaluated** multiport's maximum singular value. Use the same passive representation for signal and noise. A pointwise projection can protect the frequency-domain path, but a time-domain fit also needs separate causality, passivity and fit-error checks. If enforcement remains sample-only, explicitly state that limit and report interpolated violations.

### 11. Touchstone noise interpolation can create an indefinite covariance

[Two-port deck](decks/interp.cir) · [Noise parameters](decks/amp.s2p) · [Parameter conversion](../crates/rspice-core-devices/src/device/nport/noise.rs#L66) · [Interpolation](../crates/rspice-core-devices/src/device/nport/noise.rs#L124) · [Factorization](../crates/rspice-core-devices/src/device/nport.rs#L197)

Both endpoints recover Rn = 5 Ω. The midpoint silently returns **41.679 Ω**. The endpoint minimum noise factors are 2.2 and 1.08, and Γopt is −0.6 and +0.6. For the implemented input covariance, a nonnegative determinant requires 0 ≤ Fmin − 1 ≤ 4 Rn Re(Yopt). Both endpoints satisfy this. Componentwise interpolation gives Fmin = 1.64 and Γopt = 0, which requires **0.64 ≤ 0.40**. The pivot test stops even for a materially negative remainder.

The physical midband values are not uniquely determined by two measurements. The defect is the silent loss of positive semidefiniteness and subsequent change to the chosen interpolation. Interpolate validated voltage/current covariances on a common reference instead. This preserves constant input voltage-noise PSD and hence Rn in this example. Reject truly indefinite matrices and distinguish them from roundoff. Test covariance reconstruction, complex Γopt and unequal port references.

### 12. Conventional input noise has an undocumented physical accuracy limit in the native dialect

[Low-gain deck](decks/tiny.cir) · [Result contract](../crates/rspice-core/src/analysis/noise.rs#L1271) · [Gain floor](../crates/rspice-core/src/engine/noise.rs#L559) · [Call site](../crates/rspice-core/src/engine/noise.rs#L3897) · [Compatibility test](../crates/rspice-core/src/engine/noise.rs#L5055)

A VCVS and equal divider yield a finite gain of 5 × 10⁻¹³. The output amplitude density is 2.8789 nV/√Hz. Physical input referral gives **5,757.79 V/√Hz**. Even under `--spice-dialect best` the CLI gives **28.789 V/√Hz**, 200 times low. Every dialect uses a 10⁻²⁰ power-gain floor.

This is a deliberate compatibility convention in the engine, in conflict with the public description of native behavior. Preserve compatibility where requested. Report the physical gain, effective divisor and a flag for capped values. Honor the native contract for small nonzero gains, and report undefined referral at exact nulls without losing output noise. Check integrated noise and exports together.

## Other actionable gaps

- **PSTB documentation.** The [root table](../README.md#L127) and [core card guide](../crates/rspice-core/README.md#L150) describe the older Floquet form. The [parser explicitly rejects it](../crates/rspice-core-netlist/src/netlist/parser/periodic_cards.rs#L1557). [Current PSTB](../crates/rspice-core/src/engine/pstb.rs#L1) measures loop gain on retained shooting PSS. Use `.PSTB DEC 40 1 1meg PROBE=vprobe` after a compatible PSS. The orbit's Floquet evidence is on PSS itself. Test the published examples in CI.
- **Partial port-noise results.** A [50 Ω input shunt followed by an ideal transconductor](decks/shunt.cir) has matched noise factor 2 at 290 K. The shunt contributes as much input current noise as the matched source. With zero intrinsic output current noise, [the optimum-parameter conversion](../crates/rspice-core/src/analysis/s_param/noise_params.rs#L124) is singular and the run discards the coordinate. Preserve S, noise covariance and any defined matched noise factor, with explicit per-metric unavailability. This case fails explicitly.

## Performance work with measurements

Intel Core i7-14700K, Windows x64, release CLI. Numbers are medians of three fresh CLI invocations using its reported simulation time, including requested exports. Other builds were active on this machine. These are diagnostic comparisons with individual runs preserved in [results.txt](results.txt). They do not establish absolute throughput, a guaranteed patch speedup or relative speed against another simulator.

| Experiment | Observed medians | Interpretation |
|---|---|---|
| [Single transfer](decks/pxf_single.cir) vs [one source, all 25 input sidebands](decks/pxf_many.cir) | 651 ms vs 47 ms | **13.9×** time ratio. Same 24-harmonic diode HB and 101 offsets. Maximum complex H00 difference 8.90 × 10⁻¹⁶. |
| [Synthetic STB sweep](decks/cross.cir), 501 / 1,001 / 2,001 points | 194 / 704 / 2,491 ms | Unity crossing in every interval. The no-crossing control, changing only gain −2 to −1, takes 9 / 9 / 21 ms. |
| PSS fanout, 64 / 128 / 256 / 512 RC states | 81 / 174 / 432 / 1,565 ms | **19.3×** time for 8× states. Four total Newton iterations and 256 retained intervals at each size. This includes increasing output cost. |

1. **Reuse the existing PXF adjoint.** [Single-transfer PXF](../crates/rspice-core/src/engine/hb/pac.rs#L148) builds a full PAC matrix to [read one element](../crates/rspice-core/src/engine/hb/pac.rs#L648). For B sidebands and F offsets, that can mean B right-hand sides per offset and O(FB²) conversion storage. [Every-source PXF](../crates/rspice-core/src/engine/hb/hbxf.rs#L180) already uses an adjoint per observation. Share that path or solve just the one input column. Preserve signed sideband coordinates, output frequency, branch loads and differential references. Extend the equivalence test to nonzero and negative sidebands before switching.
2. **Bound STB post-processing.** [Stencil selection](../crates/rspice-core/src/analysis/stb.rs#L1146) walks to both ends of the defined run to select at most six samples, on each evaluation in up to 80 bisections. This introduces O(points × crossings) scanning. Bound the neighborhood, precompute bracket data once, reuse the low endpoint and stop when the midpoint stalls. Combine this work with finding 5. The stress case deliberately maximizes crossings.
3. **Batch shooting sensitivities.** [Affine PSS](../crates/rspice-core/src/engine/pss.rs#L4072) performs a period traversal per state column, [assembles a dense Jacobian](../crates/rspice-core/src/engine/pss.rs#L4419) and [qualifies Floquet modes](../crates/rspice-core/src/engine/pss.rs#L3042). Profile by phase before changing the algorithm. Reuse factorizations across blocks of tangent vectors. For large circuits, consider matrix-free Newton solves and an explicit option for selected stability modes. Never silently downgrade the stability evidence.

**Additional opportunities found by inspection**

- [Oscillator PNoise](../crates/rspice-core/src/engine/pss_noise.rs#L612) allocates a time history of dense state-transition matrices. Just the doubles for 1,024 phases × 512² entries would take 2 GiB if admitted. [Dense transpose solves](../crates/rspice-core/src/engine/pss_noise.rs#L751) and [source-by-source network solves](../crates/rspice-core/src/engine/pss_noise.rs#L881) follow. Investigate backward discrete adjoint propagation with checkpointing and a single transposed network solve per phase for all injection projections. Verify normalization and device-resolved PSDs.
- [White-noise folding](../crates/rspice-core/src/analysis/harmonic_balance/solver/periodic_ac.rs#L371) visits every sideband pair even for [stationary resistors](../crates/rspice-core/src/engine/hb/pnoise/sources.rs#L185) with a single PSD coefficient. Restrict iteration to nonzero covariance diagonals. This changes that loop from O(B²) to O(B) for a stationary source.
- [Two-tone DISTO](../crates/rspice-core/src/engine/distortion.rs#L297) repeats the fixed F2 solve and its pure second harmonic for each swept F1. Cache those two responses within the same bias and excitation. Keep mixed products frequency-dependent. This is a code-level opportunity without an estimated speedup.

## Competitive assessment

**Feature coverage is substantial.** RSpice has both shooting and harmonic balance, quasi-periodic grids, periodic transfer, sampled and oscillator noise, S-parameters, loop stability, and an unusually useful set of analytical and cross-solver regressions. That makes it a credible evaluation candidate for a scoped workflow with its own trusted references. The results above directly affect mixer gain, clock jitter, oscillator budgets and feedback signoff. I would not currently use it as the sole RF verification reference.

[Cadence's Spectre RF Option](https://www.cadence.com/en_US/home/tools/custom-ic-analog-rf-design/circuit-simulation/spectre-rf-option.html) documents distributed HB and periodic small-signal execution, microwave workflows, nonlinear X-parameters and integration with Virtuoso. Its [RF datasheet](https://www.cadence.com/en_US/home/resources/datasheets/spectre-rf-option-ds.html) also describes sampled and jitter noise analysis, envelope following, RF distortion analysis and wireless measurements. These establish comparison targets. Vendor descriptions provide no matched runtime or accuracy numbers for these RSpice decks.

Two RSpice distinctions matter in a feature comparison. The [standard envelope card](../crates/rspice-core/src/engine/hb/state.rs#L898) starts from HB and continues with transient simulation. A [separate configured multirate route](../crates/rspice-simulation/src/engine_services/envelope_fourier.rs#L166) exists. Also, [periodic capabilities](../crates/rspice-core/src/engine/analysis_capability.rs#L738) restrict which event schedules and Verilog-A operators can participate. Qualify actual model and analysis combinations.

### Suggested release gates

1. Turn the failing pairs into permanent core and CLI tests. Require converged refinements, correct numbers or an explicit unsupported/underresolved outcome. A successful solver status alone is insufficient. Include real and imaginary parts, phase references, units, noise contributors and exported metadata.
2. Run matched silicon-model decks for a commutating mixer, Gilbert cell, LNA with measured matching network, LC and ring oscillators, switched-capacitor sampler, feedback amplifier, two-tone PA and modulated envelope. Include extracted variants and process, voltage and temperature corners. Compare identical model revisions, terminations, source definitions, stabilization, solver tolerances, sample windows and noise conventions.
3. Start with proposed engineering thresholds of 0.1 dB and 1° on resolved conversion paths, 0.5 dB on noise spectra, 1° on margin and 0.1% on oscillator frequency. Require absolute tolerances near nulls, agreement on stability classification and separate integration-band checks. Tighten per application and establish reference uncertainty first.
4. Publish convergence rates, incorrect-success counts, p50/p95 elapsed time and peak memory at matched numerical error, fixed resources and equivalent output. Include failures in the denominator. Make competitive claims only for the circuit classes that clear those gates.
## Audited binary

The 44 checks in [results.txt](results.txt) used the release CLI at 4d3ea3b38f40013a80b2f209f0773f554d704e45, built together with rspice-conformance using the default features of both packages. The toolchain was rustc 1.95.0 (59807616e 2026-04-14) for x86_64-pc-windows-msvc. The CLI used default thread settings on an Intel Core i7-14700K with 28 logical processors. Integration tests used four test threads.

| Input | SHA-256 |
|---|---|
| Cargo.lock as built on Windows | 9776890AB6EAA651A87A7C7BC551C7BA09B53C5D2EFAF635BCFB08C34C555104 |
| Release executable | 44756078F8FC5D970AA904004F795FEC271D2A1EBFB55B31AC01F01A2921AA38 |
