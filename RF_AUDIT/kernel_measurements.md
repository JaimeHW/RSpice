# RF kernel measurements

Measured 2026-12-25 on Windows x86-64, Intel Core i7-14700K, Rust 1.95.0 MSVC.
The tests below use Cargo's unoptimized test profile with default features.
Commands reproduce the measurement kernels from the repository root.

## P02 · Stability crossover work

Run `cargo test --locked -p rspice-core --lib crossing_work_is_bounded_per_step -- --nocapture`.

The [counter test](../crates/rspice-core/src/analysis/stb/refinement.rs) supplies the
analytic return ratio of [cross.cir](decks/cross.cir) and a constant-gain control.
Each sweep runs from 1 Hz in 1 Hz steps. The test counts extra evaluations of that
ratio and log-coordinate visits in one margin extraction. The measurement excludes
circuit setup, the authored solves, validation on reopen and UI work.

| Authored points | Crossings | Neighbor visits | Extra ratio evaluations | Full-run neighbor scans |
| ---: | ---: | ---: | ---: | ---: |
| 501 | 500 | 3,000 | 192 | 0 |
| 1,001 | 1,000 | 6,000 | 192 | 0 |
| 2,001 | 2,000 | 12,000 | 192 | 0 |
| Each control | 0 | 0 | 0 | 0 |

The old code walked the entire defined run on each interpolation call. The
new code reads at most six defined coordinates per bracket, stops at a zero
and reuses the coefficients throughout bisection. The extra solves in this
fixture are concentrated at the low-frequency end, where a 1 Hz step spans
more than 1% in frequency. Other spectra may require different numbers of
measurements. The one-pole sparse test requires ten extra ratios in the first
interval while retaining 501 authored points.

## P06 · Fixed second tone

Run `cargo test --locked -p rspice-core --lib fixed_tone_is_solved_once_per_bias`.

The [test](../crates/rspice-core/src/engine/distortion.rs) counts actual linear
solves at F1 values of 1,024, 2,048 and 4,096 Hz with F2 fixed at 640 Hz.
It verifies one solve at 640 Hz, one at 1,280 Hz and 20 solves in total.
The prior per-point recurrence required 24 solves for that sweep. For N input
frequencies the count changes from 8N to 6N + 2. This count omits nonlinear
operator samples and the initial DC bias. The test compares every complex
voltage and current in both fundamentals and all six products against fresh
single-point analyses at identical physical tones, varying the DC bias,
excitation, resistance and temperature across five runs.

## P07 · Harmonic-balance allocations

Run `cargo test --locked -p rspice-core --lib hb_nonlinear_allocation_profile -- --test-threads=1 --nocapture`.
The [profile](../crates/rspice-core/src/analysis/harmonic_balance/solver/newton/allocation_profile.rs)
uses the [per-thread allocator counter](../crates/rspice-core/tests/common/allocations.rs).
The benchmark fixture was committed as `002850990c` and the local-array change
as `7bd1ba8bd9`. The original executable was busy with another test, so the baseline
test objects were linked under a separate name with the same MSVC linker and
cached dependencies. The optimized test executable was linked by Cargo.

Each fixture uses three nodes, a 1 MHz fundamental, eight retained harmonics
and 32 time samples. The MOS fixture has 64 parallel devices with junction
and intrinsic charge. Stamps cover all devices at one phase. Residual and dense
Jacobian measurements cover one full evaluation each. Setup, I/O and the
linear correction solve are outside the measured region. Each operation warms
once, runs once with allocation counting, then runs seven timed repetitions
without counting. The table reports the median of the seven-run medians
across nine paired runs, alternating which executable ran first. All columns
show before → after.

| Fixture | Operation | Allocation calls | Requested bytes | Peak live bytes | Time (µs) |
| --- | --- | ---: | ---: | ---: | ---: |
| Diode | Stamps | 4 → 0 | 256 → 0 | 96 → 0 | 1 → 1 |
| Diode | Residual | 93 → 29 | 10,088 → 8,040 | 3,200 → 3,200 | 82 → 76 |
| Diode | Jacobian | 153 → 89 | 45,944 → 39,800 | 15,784 → 15,784 | 215 → 203 |
| JFET | Stamps | 4 → 0 | 528 → 0 | 216 → 0 | 4 → 3 |
| JFET | Residual | 93 → 29 | 11,112 → 8,040 | 3,200 → 3,200 | 122 → 101 |
| JFET | Jacobian | 178 → 114 | 59,944 → 46,120 | 17,240 → 17,240 | 339 → 332 |
| 64 MOSFETs | Stamps | 640 → 0 | 104,960 → 0 | 384 → 0 | 343 → 218 |
| 64 MOSFETs | Residual | 12,317 → 29 | 1,154,920 → 8,040 | 3,200 → 3,200 | 5,644 → 3,929 |
| 64 MOSFETs | Jacobian | 8,303 → 111 | 2,257,288 → 45,448 | 16,712 → 16,712 | 13,421 → 12,765 |

The residual and Jacobian fingerprints agreed before and after for the diode
(`ec64addae5253295`), JFET (`1cff8913e112bb24`) and MOS (`de68b5f6667a9496`).
The tests require exact same-run repeatability, unchanged state, identical
stamp order to the public accessors and agreement between a Jacobian-vector
product and central differences along a DC perturbation. The compact stamp
storage is local to each evaluation and the counters are thread-local.

Allocation counts are the regression metric. Peak values cover counted heap
requests on the test thread only and exclude stack storage, allocator overhead
and process working memory. The integer-microsecond timings are indicative.
Other builds ran concurrently on the same host and the fixtures exercise
specific kernels. These timings do not establish a production speedup, circuit
capacity limit or comparison against a commercial simulator.
