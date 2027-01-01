# rspice-core

`rspice-core` turns a parsed SPICE deck into a circuit, runs its analyses
and reports results or typed errors. The command line, desktop and browser
workbench, and engine adapter share this engine. For running an existing
deck, start with the [CLI guide](../rspice-cli/README.md#running-a-deck).

## Architecture

1. [`Netlist::parse`](../rspice-core-netlist/src/netlist/) reads the deck.
   The first line is its title. The parser records elements, model cards,
   subcircuits, parameters, analyses and measurements.
2. [`DeckPlan::from_netlist`](src/execution/plan.rs) plans the analyses and
   sweep coordinates within `ResourceLimits`. For nested `.STEP` and `.TEMP`
   axes, the first card varies fastest.
3. The [builder](src/engine/builder.rs) flattens the hierarchy, resolves
   parameters and selects device implementations. [`CircuitData`](src/circuit/)
   stores instances in arrays by device kind.
4. The [matrix builder](src/engine/matrix.rs) reserves the modified nodal
   analysis sparsity pattern. Devices can then stamp values through cached
   indices as Newton iterations or frequency points change.
5. [Analysis drivers](src/engine/) run the circuit and produce typed results.
   [`execution`](src/execution/) supplies result documents, signal schemas,
   projections and output sinks for frontends.

## Engine modules

| Where to look | Responsibility |
| --- | --- |
| [`rspice-core-base`](../rspice-core-base/src/) | Configuration, expressions, solver types, integration, result I/O and resource limits |
| [`rspice-core-netlist`](../rspice-core-netlist/src/) | SPICE parsing, library sections, netlist expansion and control protocol |
| [`rspice-core-devices`](../rspice-core-devices/src/device/) | Native device equations and generated compact model integration |
| [`device/veriloga`](src/device/veriloga.rs) | Runtime Verilog-A devices when `veriloga` is enabled |
| [`xspice`](src/xspice/) | Code models, converters, event scheduling and digital Verilog execution |
| [`analysis`](src/analysis/) | Analysis algorithms, measurements, post-processing and result types |

The [crate root](src/lib.rs) re-exports the family crates' public modules.
For example, the implementation of `rspice_core::netlist` lives in
`rspice-core-netlist`.

## Device routing

The [native model policy](src/engine/builder/model_policy.rs) and
[generated model routing](src/engine/builder/generated_model_routing.rs)
use the element letter, model type, `LEVEL`, version and dialect.
Each generated model requires its [catalog feature](../rspice-veriloga-models/README.md#models).
Check the exact card when porting a deck. A level number alone can be ambiguous.

| Element | Native routes | Generated routes |
| --- | --- | --- |
| `M` | Berkeley MOS levels 1, 2, 3 and 6, BSIM1 (4), BSIM2 (5), MOS9 (9), BSIM3, BSIM4 (14 or 54), BSIM-SOI and VDMOS (18 or `VDMOS`) | Examples include BSIM-CMG (107, 108, 110, 111), PSP104 (104), EKV 2.6 (260), EKV3 (301), BSIM-SOI (70) and L-UTSOI (10240) |
| `Q` | Gummel-Poon (default, 0, 1 or 2) and VBIC (4, 9 or 13) | VBIC 1.3 (11 or 12), HICUM and MEXTRAM types |
| `D` | Junction diode (0 or 1), Xyce level 2 subset, ngspice geometric level 3 | `JUNCAP200` (200) and `DIODE_CMC` (2002) |
| `R` | Plain and model-card resistors | `R2_CMC` (1002), `R3_CMC` (1003) and `R2_ET_CMC` |
| `J` | JFET (1) and Parker-Skellern JFET2 (2) | None |
| `Z` | MESFET (0 or 1), MESA (2–4), HFET1 (5) and HFET2 (6) | None |
| `X` | Subcircuits and, with runtime support, authored Verilog-A modules | Catalog models by registry name |

### Dialect-sensitive cards

- **BSIM3.** Levels 8 and 49 use the 3.3.0 equations outside Xyce.
  The Xyce dialect accepts 9 and 49 for BSIM3 3.2.2 and rejects 8.
  The ngspice dialect reads 9 as MOS9. The default `BestAvailable` dialect
  selects the Xyce equations for 9 when the parameters identify BSIM3.
  Only that default dialect accepts PSpice level 7 with a BSIM3 signature.
- **EKV.** `BestAvailable` also uses the generated EKV 2.6 model for
  levels 5, 12, 44 and 55. This overrides the usual BSIM2 and fully
  depleted BSIM-SOI meanings of 5 and 55.
- **BSIM-SOI.** Native levels 55, 56 and 57 select fully depleted,
  dynamically depleted and partially depleted devices, respectively,
  subject to the EKV rule above. Level 10 selects native BSIM3-SOI under
  Xyce. In `BestAvailable`, version 4.x at level 10 selects generated B4SOI,
  as does level 58. The ngspice dialect selects B4SOI at both 10 and 58.
- **Other generated MOS models.** Xyce levels 102, 103 and 1031 select
  PSP102, PSP103 and its thermal variant. MOS level 2002 selects MVSG-CMC
  only for a version 4.x card.
- **Bipolar.** Use `HICUML0` or `HICUML2` as the model type. Numeric
  levels 8, 23, 230 and 234 are unsupported. Only the Xyce dialect maps
  levels 504 and 505 to MEXTRAM 504 and its self-heating variant.
  To request MEXTRAM 505, use its model type. VBIC levels 11 and 12
  require the generated VBIC 1.3 models in every dialect.

Unsupported MOS levels produce an error. For native BSIM4 with `TNOIMOD=1`
and `RDSMOD=0`, the series noise adjustment requires a modeled drain or
source resistance. See [model sources and limitations](../../models/README.md)
for generated-model checks and restrictions.

## Analyses

The [analysis table](../../README.md#analyses) lists deck cards and CLI
options. [`engine::capability_cell`](src/engine/analysis_capability.rs)
describes support by instance family and analysis. Additional checks
depend on the particular model, its state and the requested operating
point. An unsupported combination can therefore fail before a solve even
when the build contains the model.

### Checkpoints during device events

The [transient checkpoint reader](src/engine/transient/checkpoint.rs)
accepts formats **69, 70 and 71**. Recreate checkpoints from earlier builds
that use older formats. The writer chooses the format according to the
state needed to resume.

| Format | When the writer uses it |
| --- | --- |
| 69 | Normal checkpoint without a pending device-event restart |
| 70 | Interrupted device step with pending restart state |
| 71 | Strict breakpoint cursor, with or without a device-event restart |

A strict cursor takes precedence. Preserving the interrupted step and
any pending root search keeps a resumed run on the original time grid.

### Transient noise checkpoints

For a `.TRAN` run with `NOISEFMAX`, schedule a checkpoint within the
original run and resume with the same stop time. The checkpoint records
noise bias, source identities, filter histories, delay intervals, clocks
and circular phases. Resume checks the active sources and gains at the
saved bias. A changed length or lowest frequency for a flicker or tabulated train,
or a changed filter warm-up interval, prevents resume. A live control-stop
image cannot resume device noise after `alter`. See the [noise restart tests](tests/transient_noise_veriloga.rs).

### Verilog-A checkpoints

The [runtime state](../rspice-veriloga/src/device.rs) has its own version.
Version 23 preserves interrupted transition slopes. The reader can upgrade
versions 21 and 22 only without transition histories. Version 21 must also
have no slew or `zi_*` filter histories. For incompatible histories, rerun
from time zero to save a new checkpoint.

### Periodic analysis cards

The [periodic parser](../rspice-core-netlist/src/netlist/parser/periodic_cards.rs)
accepts case-insensitive keywords and `+` continuation lines. Each keyword
can be specified once.

```text
.PSS <gfreq> <tstab> <oscnode> <psspoints> <harms> <sciter> [KEY=VALUE ...]
.PSS KEY=VALUE ...
.PAC    DEC|LIN|OCT <np> <fstart> <fstop> INPUT=<source> [KEY=VALUE ...]
.PXF    DEC|LIN|OCT <np> <fstart> <fstop> OUT=<output> KEY=VALUE ...
.PNOISE DEC|LIN|OCT <np> <fstart> <fstop> OUT=<output> [KEY=VALUE ...]
.PSTB   DEC|LIN|OCT <np> <fstart> <fstop> PROBE=<instance> [KEY=VALUE ...]
.ENVELOPE TSTOP=<t> [MAXSTEP=<t>] [FREEZE=(<source>[,<source>...])]
```

| Card | Options |
| --- | --- |
| `.PSS` | `FUND`, `PERIODGUESS`, `AUTONOMOUS`, `OSCNODE`, `HARMS`, `TSTAB`, `TSTABPERIODS`, `MAXITER`, `TOL`, `ABSTOL`, `DAMPING`, `MAXPERIODCHANGE`, `POINTS`, `METHOD`, `VERBOSE` |
| `.PAC` | Required `INPUT`. Optional `OUT`, `SWEEPTYPE`, `RELHARMNUM`, `MAXSIDEBAND` or `SIDEBANDMIN`/`SIDEBANDMAX`, `RELTOL`, `ABSTOL`, `PACMAG`, `INCLUDEDC`, `FROM` |
| `.PXF` | Required `OUT` and either `INPUT` or `SOURCES`. Both forms support `MAXSIDEBAND`, `RELTOL`, `ABSTOL`, `FROM` |
| `.PNOISE` | Required `OUT`. Optional `INPUT`, `MAXSIDEBAND`, `INPUTSIDEBAND`, `OUTSIDEBAND`, `NOISEREF`, `INTEGRATEDNOISE`, `NOISESUMMARY`, `FROM` and [sampling controls](../rspice-core-netlist/src/netlist/parser/periodic_cards/sampling.rs) |
| `.PSTB` | Required `PROBE`. Optional `PROBE2`, `LOOP`, `NYQUIST`, `LOOPGAIN` |
| `.ENVELOPE` | Required `TSTOP`. Optional `MAXSTEP`, `FREEZE` |

The positional `.PSS` form follows ngspice's oscillator syntax, excluding
its trailing `steadycoeff` and `uic` fields. `FROM=PSS` or `FROM=HB` selects
the carrier for `.PAC`, `.PXF` and `.PNOISE`. `.PSTB` uses shooting `.PSS`
and rejects `FROM`.

- `.PAC` reports sidebands at every node. `OUT` adds the conversion matrix
  at that output.
- `.PXF INPUT=` selects one conversion path with `INPUTSIDEBAND` and
  `OUTSIDEBAND`. `SOURCES=ALL` or `SOURCES=(V1,V2)` selects the multi-source
  form instead. It accepts `SIDEBANDS` in place of `MAXSIDEBAND`, plus
  `SWEEPTYPE`, `RELHARMNUM`, `FREQAXIS` and current outputs such as `OUT=I(V1)`.
- `.PNOISE INPUT=` requests input-referred noise. If specified alongside
  `INPUT`, `NOISEREF` must agree with it.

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

## Boundaries

- [`rspice-matrix`](../rspice-matrix/README.md) provides sparse storage,
  LU factorization and linear solves.
- [`rspice-veriloga`](../rspice-veriloga/README.md) compiles Verilog-AMS
  and generates compact models against [`rspice-veriloga-runtime`](../rspice-veriloga-runtime).
- [`rspice-output`](../rspice-output) publishes files atomically.
  [`rspice-cli`](../rspice-cli/README.md) handles flags, exit codes and
  output selection.
- [`rspice-conformance`](../../tools/rspice-conformance) compares engine
  results with reference simulators.

## Entry points

- Use `Netlist::parse` for deck text and `Engine::new(SimulationConfig)`
  or `Engine::default()` to construct an engine. For a DC operating point,
  call `engine.run_dc_op_with_abort(&netlist, &abort)`. Frontends pass an
  `AbortSignal` for cooperative cancellation.
- Configure resource budgets with `ResourceLimits`. Pass the limits to
  `execution::DeckPlan::from_netlist(&netlist, &limits)` for a multi-run deck.
- [Configuration resolution](src/engine/config_resolver.rs) starts with
  frontend defaults, applies deck `.OPTIONS`, then explicit runtime overrides.
  `SpiceDialect` selects `BestAvailable` (default), `Ngspice` or `Xyce`.
- `SimulationError::descriptor()` gives callers a stable code, category
  and retry flag without parsing the message.

## Solvers and convergence

- **Sparse LU.** Set `.OPTIONS SOLVER=AUTO`, `KLU` or `FAER` in a deck,
  or use `RSPICE_SOLVER`. An explicit engine setting takes precedence over
  the environment. Circuit LU is the default for real systems and the real
  equivalent of complex systems. The default policy can fall back to faer.
  Xyce compatibility changes pivoting, scaling and fallback behavior.
- **Newton iterations.** [Convergence checks](src/engine/convergence/)
  cover tolerances, residuals and iteration limits. `ConvergencePreset`
  offers `fast`, `default` and `robust` settings. Depending on configuration,
  the engine can use GMIN stepping, source stepping, pseudo-transient
  continuation or arc-length continuation. `DampingStrategy` selects
  junction voltage limiting, a line search, both together, Bank-Rose or no
  damping.
- **Transient integration.** `SimulationConfig::default()` selects the
  trapezoidal rule. [`IntegrationMethod`](../rspice-core-base/src/numerics/integration/companion.rs)
  also supports backward Euler, Gear-2 and the `TrapGear` hybrid. Xyce
  `TIMEINT MINORD` and `MAXORD` accept orders 1 and 2.

### Choosing transient accuracy

For oscillators, compare the period and phase with a second run using a
smaller maximum step. Energy conservation alone can hide accumulated phase
error. The [oscillator regression](tests/transient/oscillator_phase.rs)
checks both quantities in a 1 nF, 1 mH tank starting at 1 V and 0 A. Over
100 periods the test limits phase error to 0.10 radians with default settings
and 0.05 radians with `.options reltol=1e-6 trtol=1`. These bounds are
specific to that circuit.

Native adaptive stepping also tracks active source frequencies and `EXP`
time constants. Negative `SIN` frequencies reverse the phase. A finite
burst ends after `NCYCLES / abs(FREQ)` seconds. Other sources or a continuing
damping envelope can still limit the step after that point.

## Persisted formats

- `execution::AnalysisResultDocument` carries typed results. Check
  `ANALYSIS_RESULT_DOCUMENT_SCHEMA` and `ANALYSIS_RESULT_DOCUMENT_VERSION`
  before reading a stored document.
- `engine::TransientCheckpoint` stores a versioned text representation.
  `TransientCheckpointEncoding::Packed` wraps the same text in a
  zlib-compressed envelope with a BLAKE3 integrity check. Resume verifies
  the deck and simulation configuration. See [checkpoint versions](#checkpoints-during-device-events).
- `engine::MonteCarloCheckpoint` stores completed trials, including
  failures, in a versioned binary journal with a checksum.
- `op_label::OpLabel` defines the operating-point labels stored in reports.

## Feature flags

| Flag | Effect |
| --- | --- |
| `parallel` | Enables parallel simulation paths using Rayon. On by default |
| `faer-parallel` | Enables Rayon support for faer. On by default in `rspice-core` |
| `veriloga` | Compiles HDL sources at elaboration. Native builds cache compiled models under the platform cache directory or `RSPICE_VERILOGA_CACHE_DIR` |
| `veriloga-native` | Enables `veriloga` and native JIT. A requested native device must compile successfully |
| `veriloga-wasm-jit` | Enables `veriloga` and browser JIT. A Web Worker compiles and instantiates the module |
| `veriloga-builtins-base` | Shared generated-model support without selecting any models |
| `veriloga-model-*` | Compiles one [generated model](../rspice-veriloga-models/README.md#models) and its integration code |
| `veriloga-builtins-noise` | Adds noise schedules to the selected models |
| `veriloga-builtins-models` | Selects all generated models without enabling noise schedules |
| `veriloga-builtins` | Selects all generated models and noise schedules |

Use the individual model flags for smaller builds. For example,
`--features veriloga-model-vbic13,veriloga-builtins-noise` includes
the VBIC13 module with noise. See [Cargo.toml](Cargo.toml) for the
complete feature list, including test instrumentation.

## Building and testing

Run these commands from the workspace root. The package disables automatic
library tests and doctests. Specify `--lib` to run unit tests.

```bash
cargo test --locked -p rspice-core
cargo test --locked -p rspice-core --lib
cargo test --locked -p rspice-core --features veriloga --test veriloga
cargo test --locked -p rspice-core --features veriloga-native --test veriloga
cargo test --locked -p rspice-core --features veriloga-model-diode-cmc \
    --test generated generated_veriloga_feature_shards::
```

For WebAssembly, see the [browser and Node.js test runner](../../tools/ci/wasm_tests.py).
The [matrix guide](../rspice-matrix/README.md#testing) covers solver tests
and benchmarks.

Licensed under the [RSpice License](../../LICENSE).
