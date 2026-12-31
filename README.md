<div align="center">

<img src="assets/brand/logo.svg" alt="RSpice logo" width="140" />

# RSpice

A **SPICE circuit simulator** for analog, mixed-signal and RF design, written in Rust.

<a href="https://rspice.app/ide/"><img src="assets/brand/try-browser.svg" alt="Try in your browser" /></a>
&nbsp;
<a href="#quick-start"><img src="assets/brand/build-source.svg" alt="Build from source" /></a>
<br />
<sub>The browser IDE is experimental and requires WebGPU. No installation needed.</sub>

[![License](https://img.shields.io/badge/license-source--available-informational?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.95-orange?style=flat-square)](rust-toolchain.toml)
[![Platform](https://img.shields.io/badge/platform-windows%20%7C%20macos%20%7C%20linux-lightgrey?style=flat-square)](https://github.com/JaimeHW/RSpice)

[Quick start](#quick-start) · [Analyses](#analyses) · [Devices](#devices) ·
[Dialect](#netlist-dialect) · [Interfaces](#interfaces) ·
[Validation](#validation) · [Repository](#repository)

<img src="assets/screenshots/three-phase-inverter.png" alt="Three-phase MOSFET inverter with the high-side and low-side driver sheets expanded under XU and XV, sheet properties on the right, and three filtered output voltages plotted below" width="100%" />

<em>A Verilog PWM controller drives three instances of the same two-sheet gate driver. The plot shows the filtered 400 Hz outputs, 120° apart.</em>

<img src="assets/screenshots/results-sar-adc.png" alt="Results workspace showing a 12-bit SAR ADC with DOUT expanded into twelve logic traces above the sine input and the staircase reconstructed from the output codes" width="100%" />

<em>The 12-bit SAR ADC samples at 1.25 MS/s. The cursors mark two consecutive sample pulses 800 ns apart.</em>

<img src="assets/screenshots/rf-smith-chart.png" alt="Smith chart of an amplifier’s S11 and S22 from 600 MHz to 4.2 GHz with available gain circles and two-port stability measurements" width="100%" />

<em>At 2.4 GHz, the amplifier has an input return loss of 13.43 dB relative to 50 Ω.</em>

</div>

---

## Quick start

With [Rust](https://rustup.rs/) installed, clone RSpice.

```bash
git clone --depth 1 https://github.com/JaimeHW/RSpice.git
cd RSpice
```

**Launch the desktop app**

```bash
cargo run --release -p rspice-app
```

**Or simulate a circuit from the command line**

Save this RC low-pass filter as `rc.sp` in the `RSpice` folder.

```spice
* RC low-pass step response
V1 in 0 PULSE(0 5 0 100n 100n 1m 2m)
R1 in out 1k
C1 out 0 100n

.TRAN 1u 1m
.MEAS TRAN vpeak    MAX V(out) FROM=0 TO=1m
.MEAS TRAN risetime TRIG V(out) VAL=0.5 RISE=1 TARG V(out) VAL=4.5 RISE=1
.END
```

Run the simulation.

```bash
cargo run --release -p rspice-cli -- run rc.sp
```

```console
✓ Transient complete: 1051 time points computed
  Measurement Results (TRAN, 2):
    VPEAK = 4.999773e+00
    RISETIME = 2.197207e-04
```

## Analyses

Use these cards in a SPICE netlist with `rspice run`. The
[CLI manual](crates/rspice-cli/README.md#analysis-cards) covers the order of
analyses and [control scripts](crates/rspice-cli/README.md#control-scripts).

| Analysis | Netlist card |
| --- | --- |
| DC operating point | `.OP` |
| DC sweep | `.DC` |
| Transient response | `.TRAN` |
| Small-signal AC response | `.AC` |
| Noise | `.NOISE` |
| Distortion | `.DISTO` |
| Transfer function | `.TF` |
| Pole-zero analysis | `.PZ` |
| Sensitivity | `.SENS` |
| Loop stability | `.STB` |
| S-parameters | `.SP` |
| Parameter sweep | `.STEP` |
| Temperature sweep | `.TEMP` |
| Monte Carlo | `.MC` |
| DC mismatch | `.DCMATCH` |
| AC mismatch | `.ACMATCH` |
| Measurements | `.MEAS` |
| Fourier analysis of a transient | `.FOUR` |
| Transient spectrum | `.FFT` |

| Periodic and quasi-periodic analysis | Netlist card | Run after |
| --- | --- | --- |
| Periodic steady state | `.PSS` | — |
| Harmonic balance | `.HB` | — |
| Periodic AC response | `.PAC` | `.PSS` or `.HB` |
| Periodic transfer function | `.PXF` | `.PSS` or `.HB` |
| Periodic noise | `.PNOISE` | `.PSS` or `.HB` |
| Periodic loop stability | `.PSTB` | `.PSS` |
| Periodic S-parameters | `.PSP` | `.PSS` |
| Harmonic balance S-parameters | `.HBSP` | `.HB` |
| Envelope following | `.ENVELOPE` | `.HB` |
| Quasi-periodic steady state | `.QPSS` | — |
| Quasi-periodic AC response | `.QPAC` | `.QPSS` |
| Quasi-periodic transfer function | `.QPXF` | `.QPSS` |
| Quasi-periodic noise | `.QPNOISE` | `.QPSS` |
| Quasi-periodic S-parameters | `.QPSP` | `.QPSS` |

Use `--corners` and `--corner-lib` with `rspice run` for
[process corners](crates/rspice-cli/README.md#process-corners).
For optimization and harmonic balance noise analysis, use
[`rspice study`](crates/rspice-cli/README.md#structured-studies-study).

<details>
<summary>Example · Measure periodic loop gain and phase margin</summary>

Save this netlist as `loop.cir` and run `target/release/rspice run loop.cir`.
The `.PSTB` sweep uses the zero-volt source `Vprobe` to measure loop gain.
Expect a unity-gain crossover near 1.732 kHz and a phase margin near 120°.

```spice
* Periodic loop gain
E1 eo 0 ctrl 0 -2
Vprobe eo x 0
R1 x ctrl 1k
C1 ctrl 0 159.154943091895n
Vp pump 0 SIN(0 1 10meg)
Rp pump 0 1k
.PSS FUND=10meg HARMS=4 POINTS=64
.PSTB DEC 40 1 1meg PROBE=Vprobe
.end
```

</details>

## Devices

| Device family | Netlist prefix | Built-in support |
| --- | --- | --- |
| Passives | `R`, `C`, `L` | Resistors, capacitors and inductors |
| Magnetics | `K`, `L` | Coupled inductors, transformers and saturable inductors with Jiles–Atherton hysteresis |
| Independent sources | `V`, `I` | Voltage and current sources with DC, AC, pulse, sine, piecewise-linear and noise signals |
| Controlled sources | `E`, `F`, `G`, `H` | VCVS, CCCS, VCCS and CCVS |
| Behavioral sources | `B` | Voltage and current sources defined by expressions |
| Switches | `S`, `W` | Voltage-controlled and current-controlled switches |
| Diodes | `D` | SPICE diode models, levels 0–3 |
| Bipolar transistors | `Q` | NPN and PNP BJTs with Gummel–Poon and VBIC models |
| MOSFETs | `M` | NMOS and PMOS, MOS1/2/3/6, MOS9, BSIM1–4, BSIM-SOI and power VDMOS |
| JFETs | `J` | N-channel and P-channel JFETs, including Parker–Skellern JFET2 |
| MESFETs and HFETs | `Z` | MESFET, MESA, HFET1 and HFET2 |
| Transmission lines | `T`, `O`, `Y`, `P`, `U` | Ideal, lossy (LTRA and TXL), coupled (CPL) and distributed RC (URC) lines |
| RF networks | `S` | Multiport networks from Touchstone S-parameter files |
| Mixed-signal devices | `A` | XSPICE code models, digital logic and A/D and D/A bridges |

[Built-in subcircuits](models/spice/functional/) (`X`) include op-amps, comparators,
regulators, gate drivers, IGBTs, SCRs, TRIACs, logic gates, flip-flops and
555 timers. Use `.INCLUDE` to load your own SPICE models and subcircuits.

The optional [catalog](crates/rspice-veriloga-models/README.md#models)
adds 60 generated Verilog-A models, including BSIM-CMG, HICUM and MEXTRAM.
See [model types and levels](crates/rspice-core/README.md#device-routing)
and [model limitations](models/README.md#generated-model-checks-and-limitations).

To include the catalog, add `--features generated-veriloga-catalog` after
`--release` in the [Quick start](#quick-start) command. Run
`target/release/rspice --version --verbose` to list the models in the CLI build.

## Netlist dialect

Use `--spice-dialect` with `run`, `check` or `info` to select `rspice`,
`ngspice` or `xyce`. Support for `ltspice` and `qspice` is partial.
The [input profile](crates/rspice-cli/README.md#netlist-options) controls
how RSpice interprets the netlist.

On `rspice run`, `--solver-policy` selects numerical behavior independently
of the dialect. Use `--deck-output-dir` to let `.WAVE`, `.SAVEBIAS` and
`.control` redirects write to an existing
[output directory](crates/rspice-cli/README.md#files-requested-by-the-netlist).

## Interfaces

The desktop app, browser IDE and CLI share the same
[simulation engine](crates/rspice-core/README.md). In the app you can
draw schematics or edit netlists, set up analyses, and inspect waveforms
and Smith charts. Local simulation needs no Cloud account.

### CLI

Use `target/release/rspice` from the repository root or install the command
with `cargo install --locked --path crates/rspice-cli`. With `rspice` on
your `PATH`, you can list a deck's models and save its waveforms and
`.MEAS` results. Replace `circuit.sp` with your netlist.

```bash
rspice info circuit.sp --models --json
rspice run circuit.sp -o waves.csv -f csv --meas-file measures.json
```

See the [CLI manual](crates/rspice-cli/README.md) for
[output files](crates/rspice-cli/README.md#output-files),
[exit codes](crates/rspice-cli/README.md#exit-codes) and
[CI examples](crates/rspice-cli/README.md#ci-integration).

<details>
<summary>All CLI commands</summary>

<!-- CLI commands from Clap -->

| Command | Purpose |
| :--- | :--- |
| `rspice run` | Run a SPICE simulation |
| `rspice campaign` | Run independent decks from a versioned TOML manifest in isolated mode |
| `rspice hdl` | Run standalone digital Verilog testbenches |
| `rspice netlist` | Export the saved test of a native project as a runnable SPICE deck |
| `rspice pz-study` | Study Verilog-A sampled filters in z or approximate transport delays in s |
| `rspice health` | Probe backend liveness or numerical readiness |
| `rspice capabilities` | Describe available CLI execution routes and result representations |
| `rspice study` | Prepare and execute a versioned study over named analysis tasks |
| `rspice info` | Display netlist information without simulating |
| `rspice compile-va` | Check a Verilog-A, Verilog-AMS or supported digital module |
| `rspice check` | Validate netlist syntax and connectivity |
| `rspice convert` | Convert between output formats |
| `rspice compare` | Compare results against golden file (regression testing) |
| `rspice results` | Inspect saved evidence, measure a stored transient or export derived waveforms |
| `rspice completions` | Generate shell completions on stdout |

<!-- end CLI commands -->

</details>

### Verilog-AMS

Combine analog equations, digital logic and real-valued signals in one
netlist. The [capability matrix](crates/rspice-veriloga/README.md#capability-matrix)
lists the supported Verilog-A, Verilog-AMS and SystemVerilog features.

The [three-bit rotator](tests/verilog/ams/examples/rotate.v) uses a
[wiring header](tests/verilog/ams/examples/include/wiring.vh) to rotate
`100` to `001`. Run the [circuit](tests/verilog/ams/examples/rotate.cir)
from the repository root with `rspice` on your `PATH`.

```bash
cd tests/verilog/ams/examples
rspice compile-va -I include rotate.v --show-usage
rspice run -I include rotate.cir --no-store -f csv -o rotate.csv
```

In `rotate.csv`, `V(Q_0)` settles near **1.765 V**. The 1.8 V output drives a
1 kΩ load through 20 Ω. The other two outputs settle at 0 V.

## Validation

The [conformance suites](tools/rspice-conformance/README.md) compare circuit
results with ngspice and Xyce reference data. Some cases check only that a
deck runs or that RSpice rejects unsupported input. The
[nightly checks](.github/CI.md) also compare digital simulations with
Icarus Verilog and Verilator.

## Repository

- [Application and browser builds](crates/rspice-app/README.md#building-and-testing)
- [Engine architecture](crates/rspice-core/README.md#architecture) and [solvers](crates/rspice-core/README.md#solvers-and-convergence)
- [Verilog-AMS compiler](crates/rspice-veriloga/README.md) and [model sources](models/)
- [Test circuits](tests/) and [benchmarks](tools/rspice-bench/README.md)
- [Report a vulnerability](SECURITY.md)

## License

RSpice is source-available under the [RSpice License](LICENSE). All local
analyses are free, including for commercial use. Optional Cloud services
have separate terms and may carry fees.

RSpice acknowledges the UC Berkeley BSIM Research Group for BSIM4.
See [NOTICE](NOTICE) for third-party attributions and license terms.
