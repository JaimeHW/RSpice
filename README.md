<div align="center">

<img src="assets/brand/logo.svg" alt="RSpice logo" width="140" />

# RSpice

**An analog and mixed-signal circuit simulator, written in Rust.**

Run SPICE netlists from a command line, a desktop application, or the browser:
operating points and transient waveforms through harmonic balance and phase
noise.

[![License](https://img.shields.io/badge/license-source--available-informational?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.95-orange?style=flat-square)](rust-toolchain.toml)
[![Platform](https://img.shields.io/badge/platform-windows%20%7C%20macos%20%7C%20linux-lightgrey?style=flat-square)](https://github.com/JaimeHW/RSpice)

[Quick start](#quick-start) · [Analyses](#analyses) · [Devices](#devices) ·
[Dialect](#netlist-dialect) · [Interfaces](#interfaces) ·
[Validation](#validation) · [Repository](#repository)

<img src="assets/screenshots/three-phase-inverter.png" alt="Three-phase MOSFET inverter with the high-side and low-side driver sheets expanded under XU and XV, sheet properties on the right, and three filtered output voltages plotted below" width="100%" />

<em>A Verilog PWM controller drives three instances of the same two-sheet gate driver. The plot shows the filtered 400 Hz outputs, 120° apart.</em>

</div>

---

## Overview

RSpice simulates standard SPICE netlists. It covers DC operating point,
transient, small-signal AC, noise, distortion and sensitivity analyses, plus
the RF steady-state family: harmonic balance, periodic and quasi-periodic
steady state, and phase noise. Its device library spans the classic SPICE
elements, native BSIM3, BSIM4, BSIM-SOI and VBIC compact models, and 60
more models generated from their Verilog-A sources. Mixed-signal decks can combine
[Verilog-A, digital logic and real-number models](#verilog-ams). RSpice
inserts connect modules where analog and discrete ports share a node.

The command line, desktop app and browser share `rspice-core`. The
[capability matrix](crates/rspice-veriloga/README.md#capability-matrix)
lists which Verilog features depend on the build, model and analysis.

<p align="center">
  <img src="assets/screenshots/results-sar-adc.png" alt="Results workspace showing a 12-bit SAR ADC with DOUT expanded into twelve logic traces above the sine input and the staircase reconstructed from the output codes" width="100%" />
  <br />
  <em>The 12-bit SAR ADC samples at 1.25 MS/s. The cursors mark two consecutive sample pulses 800 ns apart.</em>
</p>

## Quick start

[rust-toolchain.toml](rust-toolchain.toml) pins Rust 1.95.0.
`rustup` selects it automatically. The validation corpora make the full
history large, so clone it shallow unless you need it.

```bash
git clone --depth 1 https://github.com/JaimeHW/RSpice.git
cd RSpice
cargo build --release -p rspice-cli
```

This builds a lean CLI. To include the generated Verilog-A compact model
catalog, build with `cargo build --release -p rspice-cli --features generated-veriloga-catalog`.
Use `target/release/rspice --version --verbose` to check the build and see
the generated model names. The `--release` profile alone leaves that feature off.

Describe a circuit, `rc_lowpass.sp`:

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

Run it:

```console
$ target/release/rspice run rc_lowpass.sp
✓ Transient complete: 1020 time points computed
  Measurement Results (TRAN, 2):
    VPEAK = 4.999773e+00
    RISETIME = 2.197212e-04
```

Write results to a file instead, in SPICE raw, ASCII raw, CSV, TSV, JSON, HDF5,
or VCD for digital and mixed-signal runs:

```bash
target/release/rspice run rc_lowpass.sp -o rc.h5 --format hdf5
```

`cargo install --path crates/rspice-cli` puts `rspice` on your `PATH`.

At the workspace root, plain `cargo build`, `cargo check` and `cargo test`
select the CLI and the application and their dependencies, not every model or
development tool. Use `-p <package>` for the tools, or `--workspace` for
everything.

## Analyses

How each analysis is requested from a deck or from `rspice run`:

| Analysis | Invoked by | Notes |
| :--- | :--- | :--- |
| Operating point | `.OP` | A deck with no analysis card runs one implicitly |
| DC sweep | `.DC` | One source, or nested two-source |
| Temperature sweep | `.TEMP` | A run axis over a list of temperatures |
| Parametric sweep | `.STEP` | A run axis over a parameter, a device or a `DATA=` table |
| Transient | `.TRAN` | Adaptive timestep, breakpoint handling, `TRNOISE` transient noise, `--checkpoint`/`--resume` segmentation |
| AC small-signal | `.AC` | Including `.AC DATA=` |
| Noise | `.NOISE` | Including `.NOISE DATA=` |
| Pole-zero | `.PZ`, `--pz-input`/`--pz-output` | |
| Transfer function | `.TF` | |
| Sensitivity | `.SENS`, `--sens-output`/`--sens-param` | DC and AC |
| Distortion | `.DISTO` | Third-order Volterra; harmonic and two-tone intermodulation |
| DC mismatch | `.DCMATCH` | |
| Fourier / THD | `.FOUR` | Post-processes a transient |
| Transient spectrum | `.FFT` | Typed spectra, Xyce-compatible windows, calibrated DC-through-Nyquist bins |
| Monte Carlo | `.MC`, `--monte-carlo` | Operating-point voltages or named `.MEAS` results per trial; gaussian, uniform or worst-case |
| Process corners | `--corners` | Reruns the deck's analyses once per corner from `--corner-lib` |
| S-parameters | `.SP`, `--sparam` | Touchstone export |
| Stability (loop gain) | `.STB` | Probes a 0 V source placed in the loop |
| Harmonic balance | `.HB`, `--hb-freq` | |
| Envelope | `.ENVELOPE` | Envelope continuation over a preceding `.HB` |
| Periodic steady state | `.PSS`, `--pss-freq` | Shooting method; driven or autonomous |
| Periodic AC, transfer function and noise | `.PAC`, `.PXF`, `.PNOISE` | Linearized around the preceding `.PSS` or `.HB`; phase noise by Floquet projection, PPV for oscillators |
| Periodic stability | `.PSTB` | Loop gain, crossover frequencies and margins around a shooting `.PSS` |
| Quasi-periodic | `.QPSS`, `.QPAC`, `.QPXF`, `.QPNOISE` | Multi-tone steady state and its small-signal analyses |
| Periodic S-parameters, HB S-parameters, HB noise | Configured studies | `rspice study` and the application |
| Optimization | Configured studies | `rspice study` and the application |
| Safe-operating-area checks | Limits on every transient | Set up and read in the application's Verify > Checks |
| Measurements | `.MEAS` | Over TRAN, DC, AC and NOISE; `GOAL`/`TOL` gates the exit status |

`.STEP`, `.TEMP` and `--corners` multiply the analyses a deck requests rather
than adding one of their own. Whether an analysis may run on a given circuit
is decided before any solver work, from one table in the engine indexed by
analysis and by the families of instances the circuit holds. A deck that asks
for something this build does not formulate is refused by name, with the
analysis, the instance and the reason, rather than approximated.

A shooting `.PSS` reports Floquet stability for the orbit. To measure loop
gain and margins, place a 0 V voltage source in the feedback path and name
it in a `.PSTB` sweep. This loop crosses unity near 1.732 kHz with a phase
margin of 120 degrees.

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

<p align="center">
  <img src="assets/screenshots/rf-smith-chart.png" alt="Smith chart of an amplifier’s S11 and S22 from 600 MHz to 4.2 GHz with available gain circles and two-port stability measurements" width="100%" />
  <br />
  <em>At 2.4 GHz, the amplifier has an input return loss of 13.43 dB relative to 50 Ω.</em>
</p>

## Devices

Every device has one descriptor behind all of its surfaces — properties,
persistence, hierarchy, rule checks, netlisting, preview, export and hardcopy.
A device whose id, registry entry, terminal contract, parameter contract or
symbol cannot be resolved fails closed; nothing falls back to a generic
two-terminal element or drops unsupported parameters.

| Family | Models |
| :--- | :--- |
| MOSFET | Native: Berkeley MOS1/MOS2/MOS3/MOS6 and ngspice MOS9, legacy BSIM1/BSIM2 (`LEVEL=4/5`, `5` outside the best-available dialect), BSIM3 3.3.0 (`LEVEL=8/49`), BSIM4 v4.8 (`LEVEL=14/54`), BSIM-SOI in FD/DD/PD variants (`LEVEL=10/55/56/57`, `55` outside the best-available dialect), and VDMOS (`LEVEL=18`). Generated: BSIM-BULK, BSIM-CMG, BSIM-IMG, PSP104, HiSIM-HV, HiSIM-SOI, HiSIM-SOTB, L-UTSOI, MVSG-CMC, EKV 2.6 (`LEVEL=260`, and `LEVEL=5/12/44/55` under the best-available dialect, as LTspice and QSPICE number it), EKV3 302.00 (`LEVEL=301`, with Xyce's defaults) and others, by model type or by their `LEVEL` |
| Bipolar | Native Gummel-Poon (`LEVEL=0/1/2`) and VBIC (`LEVEL=4/9/11/12/13`); generated HICUM/L0, HICUM/L2, MEXTRAM 505 and VBIC 1.3 |
| Junction | Diode (`LEVEL=0/1/2/3`), generated DIODE_CMC and JUNCAP200, JFET level 1, Parker-Skellern JFET2 (`NJF`/`PJF LEVEL=2`), MES/MESA/HFET-family `Z` devices, GaN HEMT |
| Passives | R / C / L with temperature coefficients, generated R2_CMC and R3_CMC resistors, coupled inductors and multi-winding transformers, saturable inductor with Jiles–Atherton hysteresis |
| Transmission lines | Ideal, lossy (LTRA, TXL), coupled multi-conductor (CPL) |
| Sources | Independent V/I with `PULSE`, `SIN`, `EXP`, `PWL`, `PAT`, `SFFM`, `AM`, and `TRNOISE` white + 1/f waveforms; E/F/G/H controlled sources; B behavioral sources; PWL-from-file sources |
| Switches & macromodels | Voltage- and current-controlled switches, op-amp macromodel |
| Mixed-signal | Verilog-AMS digital and real-number (`wreal`) modules and SystemVerilog real nettypes, with automatic connect-module insertion; ngspice's analog and event-driven code models on A-cards, with tri-state drivers and A/D–D/A bridges |
| Verilog-A | Generated compact models and externally compiled modules; see [below](#generated-verilog-a-devices) |

Unlisted `M` levels fail closed rather than falling through to the simplified
MOS equations, and BSIM-class cards raise typed errors for unported physics
rather than approximating around it. Some routes depend on context: under the
Xyce dialect `LEVEL=9` and `LEVEL=49` use Xyce's BSIM3 3.2.2 equations. The
[`rspice-core` README](crates/rspice-core/README.md#device-routing) has the
full routing table.

### Generated Verilog-A devices

Compact-model families with redistributable sources under
[models/veriloga/](models/veriloga/) are not hand-ported. They are generated to
Rust from the upstream Verilog-A and checked in under
[`crates/rspice-veriloga-models/`](crates/rspice-veriloga-models/README.md),
one reusable Cargo artifact per model; that crate's README lists all 60 models
with their features.

A deck reaches a generated device by its model name on an `X` line, or through
an ordinary element whose `.model` card names the model's type or a `LEVEL`
routed to it (`.model qh hicuml0va`, `.model dcmc d level=2002`). Each compiles
in only when its `veriloga-model-*` feature is enabled, so a build pays only
for the models it uses. The
[catalog tests](tools/rspice-conformance/src/bin/rspice_veriloga_golden.rs) compare
stored results and check derivatives numerically. Qualifying a model's
physical accuracy requires independent data for that model version.
ASM-HEMT and MVSG-CMC lack that qualification. The in-tree `Z`-device GaN
HEMT is a separate physics-based model.

#### Model qualification notes

- The [bundled HiSIM-SOTB 1.3.0 correction](models/veriloga/cmc/PROVENANCE.md)
  restores small-signal drain conductance at exactly zero VDS. Both carrier
  currents remain zero there. The slope stays zero when both channels are
  inactive. The nonzero-bias equations are unchanged.
- At equilibrium, the [catalog tests](tools/rspice-conformance/tests/veriloga_golden.rs)
  track 38 entries where the one-sided charge slopes differ. Of these, 32
  occur at `Ic1c2 = 0` in eight MEXTRAM 504/505 variants and six at
  source/drain reversal in `bsimsoi__18c250bc` and `bsimsoi_va`. The tests
  check both slopes and the branch selected at equality. The raw audit
  reports gaps because no single two-sided derivative exists.
- Harmonic balance refuses generated [BSIM-SOI 4.6.1](models/veriloga/bsimsoi_4.6.1/PROVENANCE.md)
  (`bsimsoi_va`). In the tested 1 MHz common-source stage, the floating
  body settled too slowly to verify a periodic solution against transient
  and shooting results.
- One [historical external BSIM4.8 file](crates/rspice-veriloga/README.md#testing)
  fails the native-device comparison. Its unnamed noise branches disconnect
  the internal drain and source. The linked test notes identify the exact
  file by SHA-256.

## Netlist dialect

`.SUBCKT` subcircuits are flattened during elaboration, with hierarchical path
handling and scoped parameters. `.PARAM`/`.CSPARAM` resolve at elaboration,
`.FUNC` defines functions for parameter and behavioral expressions, B-sources
compile to a bytecode expression VM, and `.IF`/`.ELSEIF`/`.ELSE`/`.ENDIF`
select at parse time. `.INCLUDE`, `.LIB` and `.MODEL` bring in model cards.
`.GLOBAL`, `.IC`, `.NODESET`, `.SAVE`/`.PROBE`, `.PRINT`/`.PLOT`, `.OPTIONS`
and `.TEMP` behave as expected, the usual engineering suffixes are accepted,
and unrecognized dot-commands surface as diagnostics rather than being silently
dropped.

HSPICE `.ALTER` and `.DATA` expand into a plan of concrete decks, each parsed
and solved independently, tagged so one run cannot overwrite another, and
spread across workers with `-j`. `--spice-dialect` picks the expression,
measurement and device semantics to match. Choose `ngspice`, `xyce` or
`rspice`. Partial `ltspice` and `qspice` profiles cover selected expression
rules and independent source defaults. The native `rspice` profile also
accepts `best` and `BEST_AVAILABLE`.

All input profiles use the native solver by default. Use `--solver-policy`
to select numerical algorithms separately.

A file name in a deck or included library needs your permission to write.
Use `--deck-output-dir results` for `.control` redirects, `.WAVE` or
`.SAVEBIAS`. The directory and any subdirectories must already exist.
To let these cards replace or append existing files, including renewal
of a bias point, also pass `--replace-deck-files`. Choose this only for
trusted decks. `.LOADBIAS` still resolves its input relative to the deck.

Selecting a dialect does not authorize Xyce output files. To export Xyce
tables, measurements and step files, use `rspice run deck.cir --spice-dialect xyce --xyce-output-dir results`.
Create the directory and any subdirectories first. Use a fresh directory
for each run. Existing files are skipped with a warning. For a single
result, use `-o FILE` instead of `--xyce-output-dir`.

Harmonic balance exports to `-o` use one-sided peak phasors in every
profile. Add `--hb-two-sided` to retain the previous Xyce CSV convention.
Xyce sidecars always use two-sided bins. For a 1 V peak cosine, the two
bins carry 0.5 V each and the one-sided phasor carries 1 V.

Beyond plain SPICE, the parser ingests SPEF (IEEE 1481) parasitics as
back-annotation onto a parsed netlist, ngspice code-model (A) cards, and
Laplace-defined sources. A fail-closed Spectre front end handles the statements
foundry model libraries and macromodels use, lowering them to canonical SPICE
with unsupported semantics raised as errors rather than guessed. LTspice `.raw`
files can be read back for comparison.

RSpice ships no model library of its own. A diode, transistor or FET placed
with no model runs the standard SPICE defaults, as LTspice's default devices
do; a zener, Schottky diode, LED or self-heating transistor must be given a
model before the design runs. The functional parts placed from the Component
shelf are authored by the RSpice project and compiled into every build, so the
repository carries no third-party SPICE libraries. Projects can import their
own model sources.

## Interfaces

### Command line

Built for scripted runs and CI.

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

Use `rspice hdl run --top tb design.v tb.v --summary -` for a
[standalone digital testbench](crates/rspice-cli/README.md#standalone-verilog-hdl-run).
Use `rspice info circuit.sp --models --json` to inspect models declared by
a deck. Running a deck prints its `.MEAS` results by default. Add
`--meas-file measures.json` to keep the measurements for automation.

For `rspice run`, exit 0 means the run was accepted under the selected
policy. By default a failed measurement exits 3 and a non-finite result
exits 80. `--allow-failed-meas` can waive a failed measurement from an
analysis that ran. Missing checks still fail. `--allow-nonfinite` separately
permits NaN or Inf in results. To require a clean run, check both the
exit status and `raw_passed` in the JSON summary. See the
[exit codes](crates/rspice-cli/README.md#exit-codes) in the CLI manual.

```bash
set -e

# Deployment readiness probe (versioned JSON, nonzero when not ready)
rspice health --json

# Quiet batch run with a JUnit report and a time budget
rspice run circuit.sp -q -o results.csv -f csv --timeout 600 \
    --summary summary.json --report-format junit --report-file results.xml

# Verify results against a golden file
rspice compare results.csv golden.csv --abstol 1e-9 --reltol 1e-6
```

[Approve a new golden](crates/rspice-cli/README.md#comparing-results-compare)
separately after reviewing the change.

Runs can also emit TAP reports, a versioned JSON run summary (`--summary`),
machine-readable measurement files, newline-delimited JSON logs
(`--log-format json`) and structured fatal diagnostics (`--error-format json`).
The full manual ships in every native release package:
[crates/rspice-cli/README.md](crates/rspice-cli/README.md).

### Desktop and browser application

An egui application with a wgpu renderer, organized as eight workspaces —
Project, Design, Simulate, Stimulus Library, Results, Verify, Models and
Netlist — covering schematic and symbol editing, analysis setup, reusable
stimulus definitions, waveform and RF result views, verification evidence,
the project's model files and the RSpice library of parts, and direct netlist
editing. Desktop, browser and tablet layouts share one workbench state and
command registry; the browser build is an experimental IDE that needs a
WebGPU-capable browser.

Publishing a design and its results as a web page, and live sessions with other
people, need an RSpice Cloud account and a build made with the addresses of
that service. Other builds, the release downloads included, do not offer them.

```bash
cargo run --release -p rspice-app --features generated-veriloga-catalog
```

### Verilog-AMS

RSpice uses one compiler for the supported Verilog-AMS 2.4 constructs in
`.va` and `.vams` files. A module can describe analog equations, digital
logic or both. The [capability matrix](crates/rspice-veriloga/README.md#capability-matrix)
covers dialects, runtime backends and analysis limits.

Use `rspice compile-va` to inspect ports and parameters. Add `--backend native`
to construct the native executable with default parameters on a supported
host. Use `rspice check` to validate deck connections and overrides,
then `rspice run` to measure the circuit.

The [relay example](crates/rspice-cli/README.md#checking-an-ideal-relay)
uses an indexed write in an analog function and sweeps a switch from open
to closed. Skipping the only voltage contribution leaves that branch open.
Executing `V(sw)<+0` shorts it. See the [branch and loop rules](crates/rspice-veriloga/README.md#switch-branches-and-loops)
for multiple contributions and current probes.

External Verilog-A sources now default to strict `limexp`. Newton iteration
limits the updates until the current and slope match the exponential.
To reproduce earlier unversioned decks, add `.options limexp=legacy` and
use `rspice compile-va --limexp legacy` when checking the source. The
`--show-usage` example includes the selected option. Generated compact
models and previously sealed project models retain their compiled equations.

Try the [three-bit rotator](tests/verilog/ams/examples/rotate.v) from the
repository root. Both commands use the same [wiring header](tests/verilog/ams/examples/include/wiring.vh).

```sh
cd tests/verilog/ams/examples
rspice compile-va -I include rotate.v --show-usage
rspice run -I include rotate.cir --no-store -f csv -o rotate.csv
rspice run console.cir --no-store
```

The [deck](tests/verilog/ams/examples/rotate.cir) connects `d[2:0]` then
`q[2:0]` in declaration order. It rotates `100` to `001`. With explicit
`.param vcc=1.8` the built-in input threshold is 0.9 V. The strong high on
`q_0` drives 1 kΩ through 20 Ω, giving 1.764706 V. [The console example](tests/verilog/ams/examples/console.cir)
prints `param=actual-text` at 1 ns. The [compiler guide](crates/rspice-veriloga/README.md#compilation-and-execution)
explains header search, bridge supplies, analysis limits, monitor behavior and
the exit statuses of analog control tasks.

The digital subset includes four-state logic, gate primitives, vectors,
hierarchy, library maps and configurations. Use `.sv` for the
[SystemVerilog-2017 subset](crates/rspice-veriloga/README.md#digital-declarations-and-timing).
It includes typed RTL, packages, fixed arrays, static interfaces and modports,
user-defined nettypes, bounded assertions and selected clocking block features.
For real signals, choose a
[numeric or four-state net](crates/rspice-veriloga/README.md#four-state-real-nets)
according to how drivers can contend or release the line.
An analog block can observe a bit edge such as `@(posedge clk[0])`
or a [computed digital expression](crates/rspice-veriloga/README.md#mixed-event-controls).

Mixed designs use basic discipline resolution by default. Set
`.options discipline_resolution=detail` to propagate continuous domains
down through a hierarchy before converter insertion.
[The compiler guide](crates/rspice-veriloga/README.md#discipline-resolution)
covers per-source settings and tracing.

Digital and mixed runs export to VCD with `rspice run --format vcd`, one wire
per digital node and one N-bit vector per declared bus (`--expand-buses` writes
member scalars for readers that cannot take vectors).

## Validation

Correctness is measured at four levels: unit tests per crate, the integration
suites under each crate's `tests/`, oracle-replay fixtures for history-coupled
device runtimes, and the corpus harnesses under [tests/](tests/) — ngspice and
Xyce alongside GF180MCU, ISCAS85, mixed-signal and paranoia suites. The digital
Verilog corpus is checked against Icarus Verilog and Verilator, two independent
implementations sharing no code with RSpice or with each other.

The **ngspice harness** runs the vendored `tests/ngspice/` suite deck by deck,
comparing row by row against ngspice reference output at 2% relative tolerance
with probe-aware absolute floors. Each deck runs in a watchdog-supervised
process, so one hung simulation cannot stall the suite. The **Xyce harness**
runs the trimmed `tests/xyce/` corpus, discovers every retained `.cir`, records
removed wrapper contracts in `RSPICE-HARNESS-MANIFEST.tsv`, and reports
unsupported Xyce contracts explicitly instead of omitting the deck.

Every executed analysis must be backed by a validation oracle, so no deck
passes silently. The nightly release run in
[.github/workflows/nightly.yml](.github/workflows/nightly.yml) fails if any
ngspice deck fails or is skipped.

```bash
# Select the core library explicitly. Its manifest disables automatic unit tests.
cargo test --locked --release --lib --tests -p rspice-core -p rspice-core-base -p rspice-core-netlist -p rspice-core-devices
cargo core-lib-test --locked --release                                # units only
cargo test --locked --release -p rspice-conformance --test ngspice_regression  # ngspice suite
cargo test --locked --release -p rspice-conformance --test xyce_regression     # Xyce corpus
```

Performance is tracked the same way: `rspice-bench` times whole simulator
processes against a locally installed ngspice over the shared decks in
[tools/rspice-bench/circuits/](tools/rspice-bench/circuits/).

## Numerics

The engine is a modified-nodal-analysis formulation with a damped Newton
solver, a merit-based line search, four convergence aids for hard circuits
(gmin stepping, source stepping, pseudo-transient continuation and arc-length
continuation), and local-truncation-error control over the transient timestep.
Real systems factor through an in-tree KLU-class sparse solver, whose stored
pivots keep refactorization cheap while the sparsity pattern holds, or through
[faer](https://crates.io/crates/faer), chosen by measured fill unless
`.OPTIONS SOLVER` says otherwise. Complex solves behind the AC-family analyses
use faer.

## Repository

**Engine**

| Crate | Purpose |
| :--- | :--- |
| [`rspice-core`](crates/rspice-core) | The simulation engine: circuits, analyses, the event-driven code models and the compiled Verilog-A device |
| [`rspice-core-base`](crates/rspice-core-base) | The engine's shared vocabulary: configuration, numerics, the sparse solver, the expression VM, waveform I/O and diagnostics |
| [`rspice-core-netlist`](crates/rspice-core-netlist) | The netlist parser, model libraries and the control protocol |
| [`rspice-core-devices`](crates/rspice-core-devices) | The built-in device models |
| [`rspice-matrix`](crates/rspice-matrix) | Sparse matrix storage and LU factorization |
| [`rspice-veriloga`](crates/rspice-veriloga) | Verilog-AMS compiler: bytecode VM, native and browser JITs, and the generator for the built-in models |
| [`rspice-veriloga-runtime`](crates/rspice-veriloga-runtime) | Runtime ABI the generated models link against |
| [`rspice-veriloga-models`](crates/rspice-veriloga-models) | The generated Verilog-A model catalog, one feature per model |
| [`rspice-units`](crates/rspice-units) | Measurement units shared by the engine and the result store |
| [`rspice-output`](crates/rspice-output) | Transactional publication of result files and checkpoints |

**Frontends**: [`rspice-cli`](crates/rspice-cli) is the `rspice` command-line
simulator, [`rspice-app`](crates/rspice-app) the desktop and browser
application.

**Application libraries**

| Crates | Purpose |
| :--- | :--- |
| [`rspice-app-workbench`](crates/rspice-app-workbench) | The workbench framework: commands, feature registration, routing, the session and its chrome, docks and tools |
| [`rspice-app-state`](crates/rspice-app-state), [`rspice-app-services`](crates/rspice-app-services), [`rspice-app-runs`](crates/rspice-app-runs) | The persisted model, the platform services under it (project lifecycle, persistence, recovery, file I/O), and the run tier that prepares, dispatches, watches and publishes runs |
| [`rspice-app-project`](crates/rspice-app-project), [`rspice-app-design`](crates/rspice-app-design), [`rspice-app-simulate`](crates/rspice-app-simulate), [`rspice-app-results`](crates/rspice-app-results), [`rspice-app-models`](crates/rspice-app-models), [`rspice-app-code`](crates/rspice-app-code) | One crate per workspace feature: its pages, documents, dialogs and actions |
| [`rspice-app-sheets`](crates/rspice-app-sheets), [`rspice-app-settings`](crates/rspice-app-settings), [`rspice-app-hardcopy`](crates/rspice-app-hardcopy), [`rspice-app-cloud`](crates/rspice-app-cloud) | Drawing sheets and title blocks; Preferences and keyboard shortcuts; Page Setup, Print and Export; the cloud account, licence and live session |
| [`rspice-design`](crates/rspice-design), [`rspice-design-model`](crates/rspice-design-model), [`rspice-schematic-editor`](crates/rspice-schematic-editor) | Schematic documents, connectivity, hierarchy, rule checks and symbols; design-management data and drawing-sheet formats; editor painting and interaction |
| [`rspice-project`](crates/rspice-project), [`rspice-project-contract`](crates/rspice-project-contract) | The project file, its workspace and save lifecycle; project identity, technology binding and library catalog records |
| [`rspice-simulation`](crates/rspice-simulation), [`rspice-simulation-contract`](crates/rspice-simulation-contract) | Source preparation, scheduling and engine adapters for the application; simulation requests and its analysis vocabulary |
| [`rspice-results`](crates/rspice-results), [`rspice-results-store`](crates/rspice-results-store), [`rspice-results-ui`](crates/rspice-results-ui), [`rspice-formats`](crates/rspice-formats) | Exact result data, calculations and result documents; the result store; the viewers; result file codecs and project result persistence |
| [`rspice-hardcopy`](crates/rspice-hardcopy), [`rspice-hardcopy-contract`](crates/rspice-hardcopy-contract) | Print and export rendering of schematics and plots; page setup, print plans and the receipts a project retains |
| [`rspice-ui-kit`](crates/rspice-ui-kit), [`rspice-fonts`](crates/rspice-fonts) | Design tokens, widgets and the plot engine; the embedded faces and the one fallback chain screen and print letter through |
| [`rspice-vocabulary`](crates/rspice-vocabulary), [`rspice-model-library`](crates/rspice-model-library), [`rspice-worker`](crates/rspice-worker) | Portable value types every application crate shares; model libraries, process corners and the parts RSpice ships; the browser module worker that runs simulations off the UI thread |

**Cloud and publication**

| Crate | Purpose |
| :--- | :--- |
| [`rspice-engine-adapter`](crates/rspice-engine-adapter) | Engine executor for the cloud worker protocol |
| [`rspice-cloud-domain`](crates/rspice-cloud-domain), [`rspice-cloud-contract`](crates/rspice-cloud-contract), [`rspice-cloud-client`](crates/rspice-cloud-client), [`rspice-cloud-live`](crates/rspice-cloud-live) | The RSpice Cloud client and both sides of a live session, vendored from their own repository |
| [`rspice-publication`](crates/rspice-publication) | The published circuit: what RSpice uploads, and the web page that shows it |

**Tools**: [`rspice-conformance`](tools/rspice-conformance) runs the
reference-simulator corpus harnesses and [`rspice-bench`](tools/rspice-bench)
the performance benchmarks; the rest of `tools/` holds the CI, release, model
and font maintenance scripts.

[models/](models/) holds the bundled SPICE and Verilog-A model sources,
including the redistributable CMC packages; [tests/](tests/) holds the vendored
simulator corpora with their manifests and notices.

## Platforms

[CI](.github/CI.md) runs native checks on Windows, macOS and Linux on x86-64
and AArch64. It runs browser tests in Firefox and Chromium, with additional
workbench checks in Nightly. Android and iOS ARM64 checks compile the portable
solver and generated models. Device interaction and mobile browser support
remain unqualified.

The Linux downloads need glibc 2.28 or newer. RHEL, Rocky and Alma 8,
Debian 10, Ubuntu 20.04 and later releases have it.

On Linux, the desktop app needs a graphics driver and keyboard support for
the active display server. For X11 sessions, including Xvfb, install
`libxkbcommon-x11-0` on Debian and Ubuntu, or `libxkbcommon-x11` on RHEL,
Rocky and Alma.

To let your browser open published pages in RSpice on Linux, copy the `share`
folder of the download into `~/.local` and put `rspice-app` on your `PATH`.

The macOS downloads carry no paid Apple signature, so macOS refuses RSpice
until you allow it. Open RSpice.app once and close the message. Then open
System Settings, choose Privacy & Security and click Open Anyway. To allow
RSpice.app and the `rspice` command together, run this in Terminal beside the
unpacked folder instead:

```bash
xattr -dr com.apple.quarantine rspice-*-apple-darwin
```

## License

RSpice is source-available under the [RSpice License](LICENSE). The standard
analyses are free for everyone, companies included. The periodic steady-state
and harmonic-balance analyses are free for individuals, schools and
universities, and organizations with fewer than 250 employees and less than
US$10 million in annual revenue; larger organizations can evaluate them for 60
days and then need a commercial license. See [NOTICE](NOTICE) for third-party
attributions and [SECURITY.md](SECURITY.md) for vulnerability reporting.

## Acknowledgments

Some device models derive from BSD-licensed ngspice 46 source, and native BSIM4
acknowledges the UC Berkeley BSIM Research Group under the upstream BSIM4
terms. Compact models come from the Compact Model Coalition; the Xyce
Regression Suite is vendored under GPL terms. Full attributions and license
texts: [NOTICE](NOTICE).
