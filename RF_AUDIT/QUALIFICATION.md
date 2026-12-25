# Running the advanced and RF qualification

The [original audit](README.md) describes the failing baseline. [Validation](VALIDATION.md) records the changes, numerical evidence and remaining limitations. Each command below runs from the repository root. Use a new output directory for every replay. The analytical programs use Python 3.10 or later and the standard library.

## Build and test

```text
cargo build --release --locked -p rspice-cli -p rspice-conformance --bin rspice
cargo test --release --locked -p rspice-core --test periodic --test small_signal --test analyses --test devices --test engine --no-fail-fast -- --test-threads=3
cargo core-lib-test --locked --no-fail-fast -- --test-threads=3
cargo test --locked -p rspice-core -p rspice-cli -p rspice-conformance --test generated --test veriloga --no-fail-fast -- --test-threads=2 veriloga_hb generated_hb generated_envelope veriloga_noise::
cargo test --locked -p rspice-cli -p rspice-core -p rspice-conformance --test advanced_outputs --test advanced_cancellation --test control_noise --test control_stability --test noise_continuous --test periodic_cards --test quasiperiodic_execution --test sp_noise_output --no-fail-fast -- --test-threads=2
cargo test --locked -j 2 -p rspice-simulation -p rspice-results -p rspice-cli -p rspice-conformance --lib --no-fail-fast -- --test-threads=2 nyquist noise stability rf_analysis sampled_pnoise
python RF_AUDIT/test_replay.py
python RF_AUDIT/replay.py target/release/rspice.exe --out target/rf-replay
```

On Linux the CLI is `target/release/rspice`. Building alongside the conformance package enables the native Verilog-A backend and a selection of generated compact models. Use the same packages, features, toolchain and build profile on both sides of a timing comparison. Do not infer release speed from a debug CLI.

To run the two normally ignored live BSIM tests, set `RSPICE_NGSPICE_EXE` to the ngspice-46 console executable, then run `cargo test --locked -p rspice-core-devices --lib live_ngspice_oracle_dc_and_charge -- --ignored --test-threads=1`.

The replay evaluates the 44 original checks and two additional cases. R44 runs even without `--bench`. Missing IDs, incomplete axes, nonfinite values and wrong complex phases fail the run. The Linux CLI job runs the mutation tests and the replay. To reproduce the historical 24/20 result, use the archived runner at `b6bc347750` against a release executable built from `4d3ea3b38f`. The current replay enforces more checks.

## Independent references

```text
python RF_AUDIT/lt_conversion.py target/release/rspice.exe --out target/rf-lt-conversion.json
python RF_AUDIT/lt_reference.py target/release/rspice.exe --out target/rf-lt.json
python RF_AUDIT/loaded_amp.py target/release/rspice.exe PATH_TO_SCIKIT_RF_WHEEL --out target/rf-load.json
python RF_AUDIT/ring.py target/release/rspice.exe --out target/rf-ring.json
python RF_AUDIT/modulation.py target/release/rspice.exe --out target/rf-modulation.json
python RF_AUDIT/sampler.py target/release/rspice.exe --out target/rf-sampler.json
python RF_AUDIT/veriloga.py target/release/rspice.exe --out target/rf-jit.json
```

* **Mixers**. [The coherent probe](lt_conversion.py) projects LTspice output over 100 LO periods at offsets of one and two percent of the carrier. All paths are linear in the probe amplitude. Its negative-frequency image misses the measured bin. The two maximum steps are 1/512 and 1/1024 of the carrier period. Require agreement within 1e-6 between LTspice resolutions, with the analytical transfer and between simulators. Require RSpice error under 1e-8 against the same analytical transfer. The four-stage chain needs tight transient tolerances to distinguish integration error from solution error.
* **JFET**. The [LTspice driver](lt_reference.py) accepts `--lt PATH`. It runs the installed simulator in batch mode and integrates the uncompressed transient current over four settled periods. It compares two-sided complex coefficients using the negative exponential convention. HB peak phasors are divided by two. DC is unscaled. The absolute error bound is 10 nA for DC and H1. The off-nominal temperature cases use shooting.
* **Loaded amplifier**. Supply the [scikit-rf 2.3.0 wheel](https://pypi.org/project/scikit-rf/2.3.0/#files) as a ZIP-compatible file. [The script](loaded_amp.py) reads only the measured ring-slot one-port and checks its SHA-256. No installation or redistribution of the measurement is required. The input shunt has normalized admittance `y = (1-S11)/(1+S11) + jωCpad·50`. An ideal active input match adds unit conductance without thermal noise. The output has a thermal 50 Ω load. Matched gain is `-50gm/(2+y)`. Matched noise factor at the swept reference temperature is `1 + Re(y) + 1/|gain|²`. The short-circuit current covariance is checked separately in units of 4kT/50. Limits are 1e-8 absolute in each normalized quantity. Frequency rounding of the original file is bounded by 0.5 Hz.
* **Rings**. [Three exact RC cases](ring.py) have angular frequency √3/(RC). Radial feedback fixes the amplitude. Check both autonomous frequency and absolute phase diffusion against the equations. Also compare against settled transient periods, including a fourth saturating-inverter ring. Only the three exact cases have a noise reference.
* **PA and envelope**. [The modulation driver](modulation.py) uses independent two-angle quadrature on nonlinear currents and applies the load at each signed physical frequency. It checks HB, QPSS and intermodulation products. It separately measures carrier continuation against a causal AM response and checks both first modulation sidebands at two time resolutions. These are synthetic behavioral circuits. Changes in gain, supply, temperature or added capacitance do not model a foundry process distribution or layout extraction.
* **Sampler**. [The C11 test](sampler.py) distinguishes a Verilog-clocked PSS from an analog-clocked periodic linearization. It checks the held voltage and records explicit refusals. With PULSE clocks it checks the complex transfer including aperture and hold delay and the sampled thermal spectrum of the charge-sharing network at three corners. The relative error bound is 1e-4.
* **Verilog-A**. [One and 32 runtime instances](veriloga.py) have the same parallel equivalent of 1 kΩ driving 100 pF. The CLI must identify the native JIT. Compare every HB bin and 101 complex PXF offsets against the RC transfer function, and check 21 periodic noise offsets, their input referrals and each individual white-noise contributor. Bounds are 1e-9 absolute for transfers and 1e-8 relative for PSDs.

## Performance controls

```text
python RF_AUDIT/fanout.py BASELINE_EXE CANDIDATE_EXE --out target/rf-rc.json
python RF_AUDIT/benchmark.py BASELINE_EXE CANDIDATE_EXE --runs 5 --out target/rf-cost.json
```

[The RC reference](fanout.py) solves the independent complex tridiagonal phasor equations. Sturm counts on the symmetric capacitance-scaled conductance matrix give every continuous decay rate. Each numerical multiplier must be real, positive, stable and accompanied by a qualified certificate of full order. The program checks all waveform samples, a 1 mV analytical voltage bound, a 0.1% decay-rate bound, the exact before/after grid, and tighter differences of 10 nV and 1e-7 relative in rate.

[The paired timer](benchmark.py) launches cold CLI processes in alternating order and includes import, simulation and export. It stores raw wall seconds, the CLI simulation time, executable hashes, errors and peak process working sets on Windows. Disk caches may remain warm. The nearest-rank p95 of a short series is the largest observation. For a release decision on speed, run more repetitions on an otherwise idle system at fixed power settings. The [kernel measurements](kernel_measurements.md) isolate allocation and operation counts from process overhead.
