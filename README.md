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

In the [browser IDE](https://rspice.app/ide/), choose **Help → Examples…**
and select **Voltage Divider**. Click **Open**, then **Run**. Two 10 kΩ
resistors split the supply equally. At 5 V, `V(out)` should read **2.5 V**.

### Build from source

Install Git, [rustup](https://rustup.rs/) and your platform's C compiler and
linker. The [toolchain file](rust-toolchain.toml) selects Rust 1.95.0.

```bash
git clone --depth 1 https://github.com/JaimeHW/RSpice.git
cd RSpice
```

#### Desktop app

Launch the schematic editor and waveform viewer on Windows, macOS or Linux.

```bash
cargo run --locked --release -p rspice-app
```

On Linux with X11, install `libxkbcommon-x11-0` on Debian or Ubuntu, or
`libxkbcommon-x11` on RHEL, Rocky or AlmaLinux.

#### Command line

Build the CLI and run the included
[RC low-pass filter](crates/rspice-cli/tests/fixtures/cli_release/rc.sp).

```bash
cargo build --locked --release -p rspice-cli
target/release/rspice run crates/rspice-cli/tests/fixtures/cli_release/rc.sp --no-store
```

For a 5 V step, expect `VPEAK` near **5 V** and `RISETIME` near **220 µs**.
The 1 kΩ resistor and 100 nF capacitor give a 100 µs time constant.
The rise from 10% to 90% takes about 2.2 time constants.

To include the optional [Verilog-A catalog](#devices) in either build,
append `--features generated-veriloga-catalog` to the Cargo command.
Run `target/release/rspice --version --verbose` to list the generated
models in the CLI.

## Analyses

Use these cards in a SPICE netlist with `rspice run`. The
[CLI manual](crates/rspice-cli/README.md#analysis-cards) covers the order of
analyses and [control scripts](crates/rspice-cli/README.md#control-scripts).

| Analysis | Netlist cards |
| --- | --- |
| Operating point, DC sweep and transient response | `.OP`, `.DC`, `.TRAN` |
| AC response, noise and distortion | `.AC`, `.NOISE`, `.DISTO` |
| Transfer function, poles and zeros, sensitivity and loop stability | `.TF`, `.PZ`, `.SENS`, `.STB` |
| Parameter and temperature sweeps, Monte Carlo and mismatch | `.STEP`, `.TEMP`, `.MC`, `.DCMATCH`, `.ACMATCH` |
| Measurements, Fourier analysis and spectra | `.MEAS`, `.FOUR`, `.FFT` |
| S-parameters | `.SP`, `.PSP` after `.PSS`, `.HBSP` after `.HB`, `.QPSP` after `.QPSS` |
| Periodic steady state, harmonic balance and envelope | `.PSS`, `.HB`, `.ENVELOPE` after `.HB` |
| Periodic AC, transfer function and noise | `.PAC`, `.PXF`, `.PNOISE` after `.PSS` or `.HB` |
| Periodic loop stability | `.PSTB` after `.PSS` |
| Quasi-periodic steady state and small-signal analyses | `.QPSS` followed by `.QPAC`, `.QPXF` or `.QPNOISE` |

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

RSpice supports passive components, independent and controlled sources,
behavioral sources, switches and transmission lines. Native semiconductor
models include BSIM3, BSIM4, BSIM-SOI and VBIC.

The [built-in library](models/README.md) includes functional subcircuits and
[named parts](models/spice/parts/) such as the 1N4148 and 2N7002. You can use
these names without an `.INCLUDE`. Your own definitions take precedence.

The optional [catalog](crates/rspice-veriloga-models/README.md#models) adds
60 generated Verilog-A models, including variants of BSIM-CMG, HICUM and
MEXTRAM. The [dialect, model type and level](crates/rspice-core/README.md#device-routing)
determine which implementation a `.MODEL` card selects. For example, VBIC
levels 11 and 12 require the generated VBIC 1.3 models. See the
[model limitations](models/README.md#generated-model-checks-and-limitations).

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
