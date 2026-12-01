<div align="center">

<img src="assets/brand/logo.svg" alt="RSpice logo" width="140" />

# RSpice

**An analog and mixed-signal circuit simulator, written in Rust.**

Run SPICE netlists from a command line, a desktop application, or the browser:
operating points and transient waveforms through harmonic balance and phase
noise.

[![License](https://img.shields.io/badge/license-source--available-informational?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.94-orange?style=flat-square)](rust-toolchain.toml)
[![Platform](https://img.shields.io/badge/platform-windows%20%7C%20macos%20%7C%20linux-lightgrey?style=flat-square)](https://github.com/JaimeHW/RSpice)

[Quick start](#quick-start) · [Analyses](#analyses) · [Devices](#devices) ·
[Dialect](#netlist-dialect) · [Interfaces](#interfaces) ·
[Validation](#validation) · [Repository](#repository)

<img src="assets/screenshots/schematic-cross-probe.webp" alt="The schematic editor with the LM741 example: the probed input and output nets take their trace colours, and the Plot dock below shows the op-amp's input and amplified output with cursors A and B one period apart" width="100%" />

<img src="assets/screenshots/results-mixed-signal.webp" alt="The Results workspace on an 8-bit SAR ADC built from a Verilog register and testbench, a Verilog-A comparator and a SPICE capacitor DAC: clock, sample, comparator and end-of-conversion logic lanes, the output code as a hex bus expanded into its eight bits, the sine input against the DAC's reconstructed staircase, and cursors A and B spanning one conversion" width="100%" />

</div>

---

## Overview

RSpice simulates standard SPICE netlists. It covers DC operating point,
transient, small-signal AC, noise, distortion and sensitivity analyses, plus
the RF steady-state family: harmonic balance, periodic and quasi-periodic
steady state, and phase noise. Its device library spans the classic SPICE
elements, native BSIM3, BSIM4, BSIM-SOI, VBIC and EKV compact models, and 60
more models generated from their Verilog-A sources. Mixed-signal decks are
first-class: RSpice implements both halves of Verilog-AMS, so digital and
real-number modules simulate alongside the analog solve, with connect modules
inserted automatically where a deck node joins analog and discrete ports.

One engine sits behind every interface. The command line and the desktop and
browser application run the same `rspice-core` code, so a result never depends
on how the run was launched. Where a deck needs physics RSpice does not have,
the answer is a typed error naming the parameter or model level responsible,
never a silent approximation.

## Quick start

The toolchain is pinned to Rust 1.94 by [rust-toolchain.toml](rust-toolchain.toml);
rustup picks it up automatically.

```bash
git clone https://github.com/JaimeHW/RSpice.git
cd RSpice
cargo build --release -p rspice-cli
```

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
| Periodic stability | `.PSTB` | Floquet multipliers of a shooting `.PSS` |
| Quasi-periodic | `.QPSS`, `.QPAC`, `.QPXF`, `.QPNOISE` | Multi-tone steady state and its small-signal analyses |
| Periodic S-parameters, HB S-parameters, HB noise | Configured studies | `rspice study` and the application |
| Optimization | Configured studies | `rspice study` and the application |
| Safe-operating-area checks | Limits on every transient | Set up and read in the application's Verify > Checks |
| Measurements | `.MEAS` | Over TRAN, DC, AC and NOISE; `GOAL`/`TOL` gates the exit status |

`.STEP`, `.TEMP` and `--corners` multiply the analyses a deck requests rather
than adding one of their own. Whether an analysis may run on a given circuit
is decided before any solver work, and a refusal names the analysis, the
instance and the reason. The decision is one table in the engine, indexed by
analysis and by the families of instances the circuit holds:

<!-- support table: written from engine::capability_cell by crates/rspice-core/tests/engine/capability_support_table.rs -->

| Analysis | SPICE device | XSPICE analog code model | XSPICE event-driven code model | Verilog-A instance | Generated Verilog-A instance | Mixed Verilog-AMS instance | Real-valued event net |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| Operating point | yes | yes | yes | yes | yes | yes | yes |
| DC sweep | yes | yes | yes | yes | yes | yes | yes |
| AC analysis | if (1) | yes | yes | yes | yes | yes | yes |
| Noise analysis | if (1) | yes | yes | yes | yes | yes | yes |
| Transfer function | if (1) | yes | yes | yes | yes | yes | yes |
| S-parameter analysis | if (1) | yes | yes | yes | yes | yes | yes |
| STB analysis | if (1) | yes | yes | yes | yes | yes | yes |
| Pole-zero analysis | if (1) | if (2) | yes | if (3) | yes | if (3) | yes |
| Sensitivity analysis | if (1) | yes | yes | yes | yes | yes | yes |
| Distortion analysis | if (1) | yes | yes | yes | yes | yes | yes |
| Transient analysis | yes | yes | yes | yes | yes | yes | yes |
| Transient noise | if (4) | yes | yes | if (5) | if (5) | if (5) | yes |
| Fourier analysis | yes | yes | yes | yes | yes | yes | yes |
| FFT analysis | yes | yes | yes | yes | yes | yes | yes |
| Parameter sweep | yes | yes | yes | yes | yes | yes | yes |
| PSS analysis | if (6) | if (6) | no (a) | if (7) | if (8) | no (a) | no (a) |
| Harmonic-balance analysis | if (9) | if (9) | no (a) | if (10) | if (11) | no (a) | no (a) |
| PAC analysis | if (12) | if (12) | no (a) | if (13) | if (14) | no (a) | no (a) |
| Pnoise analysis | if (15) | if (15) | no (a) | if (16) | if (17) | no (a) | no (a) |
| PXF analysis | if (12) | if (12) | no (a) | if (13) | if (14) | no (a) | no (a) |
| PSTB analysis | if (18) | if (18) | no (a) | if (19) | if (20) | no (a) | no (a) |
| Envelope analysis | if (21) | if (21) | no (a) | no (b) | no (c) | no (a) | no (a) |
| Quasi-periodic analysis | if (21) | if (21) | no (a) | no (d) | no (e) | no (a) | no (a) |

A restricted cell runs the instances its condition admits and refuses the others by name:

- (1) every native device model whose charge and small-signal equations this build implements
- (2) every instance whose dynamic state exports a complete rational G + sC descriptor
- (3) every Verilog-A analog body without absdelay, zi_* or idtmod, whose ddt, idt and laplace_* operators become explicit G + sC descriptor states
- (4) every native noise mechanism the transient-noise render plan can render: white, flicker and tabulated sources, without burst noise, BSIM4 tnoiMod=2 correlated thermal noise or a noise-only private row
- (5) every Verilog-A noise process whose shaping is rational: white, flicker and tabulated noise, and noise shaped through ddt, idt or laplace_* with bias-independent filter dynamics, without absdelay, zi_* or idtmod on its path
- (6) every instance whose declared periodic contracts admit it, and on a driven orbit voltage- and current-controlled switches, by event shooting
- (7) by native shooting, every Verilog-A module whose analog body is memoryless equations and `ddt` of the charges and fluxes it contributes, with no voltage contribution that stores no flux, no other `ddt`, no idt, laplace_*, absdelay, idtmod or zi_*, no transition, slew, cross, above, timer or last_crossing, no $abstime and no variable kept between time points, its charges integrated over the period from the node voltages the period starts at and each flux from its branch current; on a driven orbit, by event shooting, every other module without laplace_*, absdelay, idtmod or zi_* whose events and the values they write come back every period
- (8) every generated compact model harmonic balance admits whose residual is F(x) + dQ(x)/dt with nothing kept between evaluations, unless harmonic balance carries both a `ddt` and an `idt` of it as unknowns of their own; its charges are integrated over the period from the state the period starts at, with the nodes its own voltage contributions tie taken as one, each `idt` from its initial condition as a coordinate of its own, and each voltage contribution that stores flux (an inductance) from its branch current as a coordinate of its own
- (9) every instance whose declared periodic contracts admit it
- (10) every Verilog-A module whose analog body is memoryless equations, `ddt` (of a charge it contributes, or carried as an unknown of its own), `idt` with an initial condition, which fixes its DC output, rational `laplace_*` filters with no pole at the origin, `absdelay` by a fixed delay, and `$abstime` read periodically over the analysis period, with no transition, slew, cross, above, timer, last_crossing, idtmod, zi_* or variable kept between time points
- (11) every generated compact model whose harmonics a settled-transient fixture confirmed and whose generator proved its residual memoryless equations plus `ddt` (of a charge it contributes, or carried as an unknown of its own) and `idt` with an initial condition that fixes its DC output: no idtmod, cross, above, timer, last_crossing or $abstime in its equations, no `ddt` or `idt` a bias-dependent condition switches, and no variable the next evaluation reads back after the body assigned it
- (12) every instance whose declared periodic contracts admit it, and on an event shooting orbit voltage- and current-controlled switches whose controls carry no small signal where they change
- (13) on a harmonic-balance carrier, every Verilog-A module harmonic balance admits; on a shooting (PSS) carrier, every one both shooting and harmonic balance admit
- (14) every generated compact model harmonic balance admits, on a harmonic-balance or a shooting (PSS) carrier
- (15) every instance whose declared periodic contracts admit it, and on an event shooting orbit voltage- and current-controlled switches whose controls carry no noise where they change, for driven noise from white sources, output-referred or sampled at a phase
- (16) every Verilog-A module periodic AC admits on the same carrier, its white_noise and flicker_noise processes sampled over the orbit
- (17) every generated compact model periodic AC admits on the same carrier, its white_noise and flicker_noise processes sampled over the orbit at the orbit's value of every operator it carries as an unknown, for a model whose noise beside those operators was checked against shooting and its own .noise
- (18) every instance whose declared periodic contracts admit it, and on a driven orbit voltage- and current-controlled switches, read through the monodromy event shooting certifies over the coordinates the period remembers, switches whose controls a circuit state drives included
- (19) every Verilog-A module PSS admits, read through the monodromy of the orbit it solves: by native shooting, a module whose state is the charges it contributes, autonomous orbits included; on a driven orbit, by event shooting, every other module without laplace_*, absdelay, idtmod or zi_* whose events and the values they write come back every period, its ddt and idt states and real retained variables coordinates of the period map
- (20) every generated compact model PSS admits, read through the monodromy of the orbit shooting solves: its charges are coordinates of the period map from the state the period starts at
- (21) every instance whose declared envelope and periodic contracts admit it

A refused cell refuses on the family's first instance:

- (a) `analysis.mixed_signal.discrete_state`: a periodic steady state with a running discrete state has no formulation yet: the digital half's event queue, process resumptions and drivers are not part of a period map; a transient runs the circuit with its digital half live, and transient noise (.TRAN with NOISEFMAX) gives its noise
- (b) `analysis.periodic.veriloga`: Verilog-A integration state is not part of an envelope
- (c) `analysis.periodic.veriloga`: generated Verilog-A integration state
- (d) `analysis.periodic.veriloga`: runtime Verilog-A devices without exact HB charge/noise capability metadata
- (e) `analysis.periodic.veriloga`: generated Verilog-A compact-model equations

<!-- end of support table -->

## Devices

Every device has one descriptor behind all of its surfaces — properties,
persistence, hierarchy, rule checks, netlisting, preview, export and hardcopy.
A device whose id, registry entry, terminal contract, parameter contract or
symbol cannot be resolved fails closed; nothing falls back to a generic
two-terminal element or drops unsupported parameters.

| Family | Models |
| :--- | :--- |
| MOSFET | Native: Berkeley MOS1/MOS2/MOS3/MOS6 and ngspice MOS9, legacy BSIM1/BSIM2 (`LEVEL=4/5`), BSIM3 3.3.0 (`LEVEL=8/49`), BSIM4 v4.8 (`LEVEL=14/54`), BSIM-SOI in FD/DD/PD variants (`LEVEL=10/55/56/57`), VDMOS (`LEVEL=18`), EKV 2.6 (`LEVEL=260`) and EKV3 (`LEVEL=301`). Generated: BSIM-BULK, BSIM-CMG, BSIM-IMG, PSP104, HiSIM-HV, HiSIM-SOI, HiSIM-SOTB, L-UTSOI, MVSG-CMC and others, by model type or by their `LEVEL` |
| Bipolar | Native Gummel-Poon (`LEVEL=0/1/2`) and VBIC (`LEVEL=4/9/11/12/13`); generated HICUM/L0, HICUM/L2, MEXTRAM 505 and VBIC 1.3 |
| Junction | Diode (`LEVEL=0/1/2/3`), generated DIODE_CMC and JUNCAP200, JFET level 1, Parker-Skellern JFET2 (`NJF`/`PJF LEVEL=2`), MES/MESA/HFET-family `Z` devices, GaN HEMT |
| Passives | R / C / L with temperature coefficients, generated R2_CMC and R3_CMC resistors, coupled inductors and multi-winding transformers, saturable inductor with Jiles–Atherton hysteresis |
| Transmission lines | Ideal, lossy (LTRA, TXL), coupled multi-conductor (CPL) |
| Sources | Independent V/I with `PULSE`, `SIN`, `EXP`, `PWL`, `PAT`, `SFFM`, `AM`, and `TRNOISE` white + 1/f waveforms; E/F/G/H controlled sources; B behavioral sources; PWL-from-file sources |
| Switches & macromodels | Voltage- and current-controlled switches, op-amp macromodel |
| Mixed-signal | Verilog-AMS digital and real-number (`wreal`) modules and SystemVerilog real nettypes, with automatic connect-module insertion; XSPICE-style analog and digital code models, tri-state drivers, A/D–D/A bridges |
| Verilog-A | Generated compact models and externally compiled modules; see [below](#generated-verilog-a-devices) |

Unlisted `M` levels fail closed rather than falling through to the simplified
MOS equations, and BSIM-class cards raise typed errors for unported physics
rather than approximating around it. A few routes depend on context: under the
Xyce dialect `LEVEL=9` and `LEVEL=49` use Xyce's BSIM3 3.2.2 equations, and
`M LEVEL=260` is the generated EKV 2.6 when that model is compiled in and the
native port otherwise. The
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
for the models it uses. All 60 models reach every shipped target, including
WebAssembly with no native JIT dependency and Android or iOS ARM64.

Catalog and round-trip checks prove a device is reachable and consistently
represented, not that it is numerically accurate; that needs comparison against
an independent reference for each compact-model version. ASM-HEMT and MVSG-CMC
have no such qualification, and the in-tree `Z`-device GaN HEMT is a
physics-style model, not a CMC one.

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
measurement and device semantics to match: `ngspice`, `xyce`, or `best` for
RSpice's most accurate evaluator with ngspice-compatible expression syntax.

Beyond plain SPICE, the parser ingests SPEF (IEEE 1481) parasitics as
back-annotation onto a parsed netlist, XSPICE code-model cards, and
Laplace-defined sources. A fail-closed Spectre front end handles the statements
foundry model libraries and macromodels use, lowering them to canonical SPICE
with unsupported semantics raised as errors rather than guessed. LTspice `.raw`
files can be read back for comparison.

One small, generic pack, [foundation](models/spice/foundation/), is compiled
into every product build; `models/spice/SHIPPING.toml` is the sole allowlist,
and release tooling fails closed on any pack it does not name. Everything under
`models/spice/` is authored by the RSpice project, so the repository carries no
third-party SPICE libraries. Projects can import their own model sources.

## Interfaces

### Command line

Built for scripted runs and CI.

| Command | Purpose |
| :--- | :--- |
| `rspice run` | Execute the analyses a netlist requests |
| `rspice study` | Check, plan and run a versioned study over named analysis tasks |
| `rspice check` | Validate syntax and connectivity |
| `rspice info` | Print parsed netlist information |
| `rspice models` | List the shipped SPICE model packs and look up parts in them |
| `rspice compare` | Compare output against a golden result |
| `rspice convert` | Convert between raw, ASCII raw, CSV, TSV, JSON, HDF5 and VCD |
| `rspice health` | Probe process liveness or parser-to-solver readiness |
| `rspice capabilities` | Describe the execution routes and result representations this build supports |
| `rspice compile-va` | Compile a Verilog-A model |
| `rspice completions` | Generate shell completion scripts |

The exit status is the verification contract: a deck whose measurements fail,
or whose results are non-finite, does not exit 0. Every nonzero code derives
from one failure category, so the status, the `--error-format json` category
field and the `--summary` report always agree. The
[CLI manual](crates/rspice-cli/README.md#exit-codes) tabulates every code.

```bash
# Quiet batch run with a JUnit report and a time budget
rspice run circuit.sp -q --report-format junit --report-file results.xml --timeout 600

# Deployment readiness probe (versioned JSON, nonzero when not ready)
rspice health --json

# Compare against a golden file, then accept a reviewed change
rspice compare results.csv golden.csv --abstol 1e-9 --reltol 1e-6
rspice compare results.csv golden.csv --bless
```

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
model and PDK binding, and direct netlist editing. Desktop, browser and tablet
layouts share one workbench state and command registry; the browser build is an
experimental IDE that needs a WebGPU-capable browser.

The application also hosts the surfaces built around a run rather than inside
it: signed model packs, published figure and report bundles,
organization-managed drawing sheets, and an optional cloud worker client.

```bash
cargo run --release -p rspice-app
```

### Verilog-AMS

Verilog-A is the analog subset of Verilog-AMS, and RSpice treats them as the
one language they are: a single compiler against LRM 2.4, with `.va` and
`.vams` sources going through the same pipeline and no mode selector between
them.

`rspice-veriloga` compiles behavioral modules through parser, semantic
analysis, canonical IR, and either a bytecode VM or the RSpice-owned native JIT
(x86-64 hosts plus AArch64 on macOS, Linux and Windows). When native mode is
requested, construction is full JIT or a typed error, never a silent fall back
to the interpreter. The same crate owns the Rust backend that produces the
generated devices above. External models compile standalone with
`rspice compile-va`; examples live in [models/veriloga/](models/veriloga/).

The discrete half is the IEEE 1364-2005 digital subset: four-state (`0 1 x z`)
logic, gate primitives, blocking and non-blocking assignment, vectors, module
hierarchy, and clause 13 library maps and configurations, driven by an event
wheel alongside the analog solve. Real-number modeling has `wreal` nets and the
four resolved forms. SystemVerilog sources (IEEE 1800-2017) add packages,
`import` and real nettypes. Mixed-discipline boundaries follow LRM 2.4 clause 7
— discipline resolution, `connect_mode` auto-insertion, `resolveto` with
`exclude`, and `merged`/`split` segmentation — and a boundary inside one HDL
design converts exactly as one at a deck node does. Semantics outside that
clause, such as Annex F.2.2 detail resolution, are refused by name rather than
approximated.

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
cargo test --release -p rspice-core                                   # unit + integration
cargo test --release -p rspice-conformance --test ngspice_regression  # ngspice suite
cargo test --release -p rspice-conformance --test xyce_regression     # Xyce corpus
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
| [`rspice-core`](crates/rspice-core) | The simulation engine: circuits, analyses, XSPICE and the compiled Verilog-A device |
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
| [`rspice-design`](crates/rspice-design), [`rspice-design-model`](crates/rspice-design-model), [`rspice-schematic-editor`](crates/rspice-schematic-editor) | Schematic documents, connectivity, hierarchy, rule checks and symbols; design-management data and the signed drawing-sheet package; editor painting and interaction |
| [`rspice-project`](crates/rspice-project), [`rspice-project-contract`](crates/rspice-project-contract) | The project file, its workspace and save lifecycle; project identity, technology binding and library catalog records |
| [`rspice-simulation`](crates/rspice-simulation), [`rspice-simulation-contract`](crates/rspice-simulation-contract) | Source preparation, scheduling and engine adapters for the application; simulation requests and its analysis vocabulary |
| [`rspice-results`](crates/rspice-results), [`rspice-results-store`](crates/rspice-results-store), [`rspice-results-ui`](crates/rspice-results-ui), [`rspice-formats`](crates/rspice-formats) | Exact result data, calculations and report documents; the result store; the viewers; result file codecs and project result persistence |
| [`rspice-hardcopy`](crates/rspice-hardcopy), [`rspice-hardcopy-contract`](crates/rspice-hardcopy-contract) | Print and export rendering of schematics, plots and reports; page setup, print plans and the receipts a project retains |
| [`rspice-ui-kit`](crates/rspice-ui-kit), [`rspice-fonts`](crates/rspice-fonts) | Design tokens, widgets and the plot engine; the embedded faces and the one fallback chain screen and print letter through |
| [`rspice-vocabulary`](crates/rspice-vocabulary), [`rspice-model-library`](crates/rspice-model-library), [`rspice-worker`](crates/rspice-worker) | Portable value types every application crate shares; model and PDK libraries, bindings and publisher trust; the browser module worker that runs simulations off the UI thread |

**Cloud and publication**

| Crate | Purpose |
| :--- | :--- |
| [`rspice-engine-adapter`](crates/rspice-engine-adapter) | Engine executor for the cloud worker protocol |
| [`rspice-cloud-domain`](crates/rspice-cloud-domain), [`rspice-cloud-contract`](crates/rspice-cloud-contract), [`rspice-cloud-client`](crates/rspice-cloud-client) | The RSpice Cloud client, vendored from its own repository |
| [`rspice-publication-contract`](crates/rspice-publication-contract), [`rspice-publish`](crates/rspice-publish), [`rspice-viewer`](crates/rspice-viewer) | Versioned schema for sealed publications, the renderer from snapshot to page bundle, and the figure runtime for published pages |

**Tools**: [`rspice-conformance`](tools/rspice-conformance) runs the
reference-simulator corpus harnesses and [`rspice-bench`](tools/rspice-bench)
the performance benchmarks; the rest of `tools/` holds the CI, release, model
and font maintenance scripts.

[models/](models/) holds the bundled SPICE and Verilog-A model sources,
including the redistributable CMC packages; [tests/](tests/) holds the vendored
simulator corpora with their manifests and notices.

## Platforms

CI builds Windows, macOS and Linux on x86-64 and AArch64, Android and iOS on
AArch64, and `wasm32-unknown-unknown` for the browser. Maturity and validation
depth vary by subsystem: a `.TRAN` on a BSIM4 deck rests on far more evidence
than a periodic-stability run. Browser use on phones and tablets is not a
qualified release target.

## License

RSpice is source-available under the
[RSpice Personal Use License](LICENSE): personal, educational and open academic
use are permitted; commercial use requires a separate license. See
[NOTICE](NOTICE) for third-party attributions and [SECURITY.md](SECURITY.md)
for vulnerability reporting.

## Acknowledgments

Some device models derive from BSD-licensed ngspice 46 source, and native BSIM4
acknowledges the UC Berkeley BSIM Research Group under the upstream BSIM4
terms. Compact models come from the Compact Model Coalition; the Xyce
Regression Suite is vendored under GPL terms. Full attributions and license
texts: [NOTICE](NOTICE).
