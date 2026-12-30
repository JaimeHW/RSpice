# rspice-veriloga

A Verilog-AMS compiler written in Rust, covering both halves of LRM 2.4: the
supported analog subset commonly called Verilog-A, and the supported discrete
subset (IEEE 1364-2005 digital constructs carrying four-state values and
real-valued nets), with connect modules inserted automatically at discipline
boundaries. There is one language and one pipeline: `.va` and `.vams` are the
same dialect here, with no mode selector between them. A host that executes
the digital half of a mixed module opts in through
`CompilerOptions::enable_ams`, which widens what a runtime report carries, not
what the front end accepts.

It is separate from `rspice-core` because it is a compiler, not an engine: four
independent backends consume one canonical artifact, and one of them runs
offline, ahead of the build, with this crate absent from the shipped link.

See the [0.1 release notes](RELEASE_NOTES.md) for examples, language modes,
backend checks and analysis limits.

## What's in here

```
source text ─▶ preprocessor ─▶ lexer ─▶ parser ─▶ semantic ─▶ IR (+ autodiff) ─▶ canonical IR
               `include/`define  tokens    AST     symbol/type  device equations      │
                                                   resolution   + derivatives         │
┌────────────────────────┬─────────────────┬─────────────────────┬────────────────────┘
▼                        ▼                 ▼                     ▼
codegen                  native/           wasm_jit/             rust_backend
bytecode CompiledModel   feature "native"  feature "wasm-jit"    feature "rust-codegen"
run by vm                machine code      one wasm module       offline Rust emitter
│                        │                 │                     │
└────────────────────────┴─────────────────┘                     ▼
                         ▼                                       rspice-veriloga-models
            device: VerilogADevice instance                      (this crate is not linked)
```

The backends are not interchangeable at run time. `vm`, `native/` and
`wasm_jit/` are driven through `VerilogADevice` in this process; `rust_backend`
runs offline and emits Rust that is checked in as feature-selectable crates
under `rspice-veriloga-models/` and compiled against the generated-model
runtime ABI.

| Module | Contents |
| :--- | :--- |
| `preprocessor` | `` `include ``/`` `define ``/`` `ifdef `` expansion; supplies the built-in `disciplines.vams` and `constants.vams` (also under their `.va` and `.h` spellings) when not found on disk; records include dependencies |
| `lexer` / `parser` / `ast` | Tokenizer, recursive-descent parser producing `SourceFile`/`Module` ASTs in both ANSI and non-ANSI port styles, and the AST types |
| `semantic` | Symbol table, type inference, discipline validation; rejects unsupported constructs with explicit errors rather than dropping them |
| `ir` / `expr_converter` | Lowering to device-equation IR; the `autodiff` submodule generates derivative assignments by symbolic forward-mode differentiation, so Jacobians are analytic rather than finite-difference |
| `canonical_ir` | Stable HIR/MIR artifact with validation, diagnostics and content digests: the single input every backend consumes |
| `codegen` / `vm` | Emits the bytecode `CompiledModel` (assignment programs, per-stamp value and Jacobian programs, reactive programs, noise metadata), and the interpreter and per-instance context that run it |
| `device` | `VerilogADevice`: the per-instance object the simulator drives |
| `native/` | RSpice-owned native JIT: full native JIT or typed construction error, no bytecode fallback. x86-64 and desktop AArch64 on macOS, Linux and Windows, with platform-native executable memory and unwind registration |
| `wasm_jit/` | Browser JIT: emits one WebAssembly module per model through `wasm-encoder` and validates it with `wasmparser`. The owning Web Worker compiles and instantiates it |
| `rust_backend` | Offline Verilog-A-to-Rust emitter: source folders, registry and support modules, manifest data and the staleness digests behind `rspice-veriloga-gen` |
| `laplace` / `zfilter` | State-space runtime for the `laplace_*` (s-domain) and `zi_*` (sampled-data) filter operators |
| `connect` / `four_state` | Connect-module insertion at discipline boundaries, with its own clause-by-clause table of the LRM 2.4 clause 7 rules and what it refuses by name; and the four-state logic values of the discrete half |
| `virtual_source` | Sealed, file-system-free source bundles: portable logical paths, includes resolved inside the bundle plus the built-in headers, and BLAKE3 identities for the source, dependency closure, compiler contract and runtime contract. The transport boundary for browser workers and retained run snapshots |
| `runtime_report` | In-memory compilation reports: the simulator ABI an artifact exposes, user-facing diagnostics with source positions, and which backends have qualified for it. Performs no file-system access |
| `specialist` / `metrics` | Structural specialization findings a model author sees; stable phase identifiers and timing and work-size reports |
| `disciplines` / `stdlib` / `types` | Discipline database, the built-in headers (LRM 2.4 physical constants), the type system, function registry and parameter-range types |
| `source` / `error` | Source maps and spans, and the `CompileError`/`CompileResult` types |
| `analog_tasks` / `analog_occurrences` / `time_scale` | Ordered analog task calls and assignment notifications shared by every lowering; declared module timing and delay rounding |
| `generated_source` / `json_float` | Data-only generated-source report types, available without `rust-codegen`; the JSON-safe float encoding serialized artifacts use |

## Boundaries

- The runtime ABI generated models link against is
  [`rspice-veriloga-runtime`](../rspice-veriloga-runtime); the generated
  artifacts are [`rspice-veriloga-models`](../rspice-veriloga-models).
- Model caching, device routing and the netlist directives that load a source
  file (`.va`, `.veriloga`, `.hdl`, `.vams` and `.verilog` all name the same
  directive) belong to [`rspice-core`](../rspice-core/README.md), whose suite
  also holds the engine-level oracle tests, as `veriloga_*.rs`.

## Entry points

Every compile starts at `VerilogACompiler::new(CompilerOptions)`. The entry
points differ along two axes: which artifact comes back, and where the source
comes from.

- `compile` / `compile_module`: source text to a bytecode `CompiledModel`.
  Compiling without a module name errors if the source declares more than one
  module, listing their names.
- `compile_runtime`: source text to a `RuntimeCompileReport`, with bytecode model
  and canonical IR from one parse, cross-validated and qualified against the
  available backends. Nothing is written to disk.
- `compile_canonical_ir` / `compile_canonical_ir_module`: the canonical
  artifact alone, for a caller that only drives a JIT or the offline emitter.
- `compile_file_runtime_with_metadata_and_control`: the same products from a path,
  returning the include dependencies preprocessing discovered.
- `compile_virtual_runtime`: the same products from a sealed
  `VirtualSourceBundle`, never touching the file system.
- `VerilogADevice::try_new(name, model, nodes)`: the instance the simulator
  drives directly, with no trait indirection: set parameters and simulation
  state, then `evaluate()` / `stamp()` / `stamp_reactive()` /
  `try_compute_jacobian()` inside the Newton loop, and `noise_sources()` for noise.
  `try_new_with_canonical_ir` is the form that admits the native JIT. The
  compiled model is shared, so a thousand instances of one model compile once.
- `rust_backend::RustTranspiler`: the offline emitter; `rspice-veriloga-gen`
  is the binary that drives it over a model tree.

```rust,ignore
let compiler = VerilogACompiler::new(CompilerOptions::default());
let report = compiler.compile_runtime(source, Some("resistor"))?;
let device = VerilogADevice::try_new("R1", report.model, &[1, 0])?;
```

## Compilation and execution

### Reproducible math

Verilog real arithmetic uses binary64. Constant evaluation, the analog
interpreter, digital real intrinsics, native and browser JITs and generated
Rust share the [portable transcendental kernels](../rspice-veriloga-runtime/src/math.rs).
The runtime pins `fpmath` 0.2.0. Basic IEEE operations, including square
root, keep their native implementation. The kernels preserve signed zero
and avoid selecting a different approximation when hardware FMA is present.
Reproducibility is a separate property from correct rounding. For example,
a power can differ by one ulp from a high precision reference.

When changing the kernels, update the canonical numeric profile and the
browser emitter version, then regenerate the catalog. The simulator's disk
cache also fingerprints the runtime and compiler sources. The direct
`rustc` emitter prelude needs `--extern fpmath=<rlib>` from the pinned
package. Cargo consumers of the generated models get it via the runtime.

### Capability matrix

Run `python3 tools/ci/veriloga_audit.py --update-versions` after changing
the serialization or browser contracts. CI checks this snapshot against
the compiler sources.

RSpice 0.1.0 uses
[canonical IR 253](src/canonical_ir/metadata.rs) and
[browser JIT ABI 28, emitter 101](src/wasm_jit/mod.rs). For a particular run, record the
target, build features and [reported backend](../rspice-core/tests/veriloga/execution_backends.rs).

| Source or backend | What it can establish | Checks and limits |
| :--- | :--- | :--- |
| `.va` and `.vams` | Both use the Verilog-AMS 2.4 subset with selected 2023 math functions. `compile-va --show-usage` prints a deck example, expanding vector ports from the left index. | [Interface and instantiation](../rspice-cli/tests/compile_va.rs). Run a deck to exercise overrides and measure the outputs. |
| Project or browser source | A virtual bundle supplies the source, dependencies and build profile. Built-in headers remain available. | [Saved profiles, relocation and export](../rspice-cli/tests/compile_va.rs). A virtual compile cannot read arbitrary files from the host. |
| Bytecode VM and native JIT | The interpreter runs bytecode. `compile-va --backend native` requires native construction with module defaults. | [Target checks](tests/runtime_compile_report.rs). The [comparison of both compiler paths](tests/route_parity.rs) requires x86-64 and `native-bytecode-contract-tests`. AArch64 needs its own run. |
| Browser JIT | The worker instantiates a WebAssembly module per model. | [Browser check](../../tools/ci/check_wasm_jit_browser.py) requires the packaged worker and Chrome or Chromium. Compiling a bundle alone leaves worker execution unverified. |
| Generated Rust | Offline generation builds selected analog models. The [emitter](src/rust_backend/canonical.rs) supports static Laplace filters, sampled filters, bounded delays, transitions and slew limits. [Control and file tasks](../rspice-veriloga-runtime/README.md#generated-control-and-file-tasks) require an explicit host. | Check [task delivery](tests/canonical_device/tasks.rs), [backend qualification](tests/runtime_compile_report.rs) and [filter histories](tests/canonical_device/filter_cases.rs) separately from [catalog comparisons](../../tools/rspice-conformance/src/bin/rspice_veriloga_golden.rs). |

| Feature or analysis | Behavior and limits | Checks |
| :--- | :--- | :--- |
| Analog branches | A [switch](#switch-branches-and-loops) can open or impose a zero voltage. A runtime loop may sum several fixed branches. | [Device stamps](tests/branch_matrix.rs), [circuit solutions](../rspice-core/tests/veriloga/branch_sources.rs) |
| Mixed events | An analog block can sample [selected and computed digital expressions](#mixed-event-controls). | [Bit edges and retries](../rspice-core/tests/veriloga/analog_event_subscriptions.rs), [hierarchy and indexing](../rspice-core/tests/veriloga/analog_change_events.rs) |
| Digital timing | The IEEE 1364-2005 subset includes conditional and edge-sensitive `specify` paths and pulse limits. [SDF annotation](#sdf-annotation) can change delays and timing checks. | [Paths](../rspice-core/src/xspice/verilog/tests/specify.rs), [SDF](../rspice-core/src/xspice/verilog/tests/sdf.rs) |
| SystemVerilog | `.sv` selects the IEEE 1800-2017 subset with packages, imports, real, integral and fixed record nettypes and four-state `logic` declarations. Use Verilog-AMS for analog blocks, disciplines and `wreal`. | [Syntax and refusals](tests/sv_grammar.rs), [execution](../rspice-core/src/xspice/verilog/tests/packages.rs) |
| Real nets | Plain `wreal` permits one driver by default. `wrealsum`, `wrealavg`, `wrealmin` and `wrealmax` combine numeric drivers. [Four-state real nets](#four-state-real-nets) can carry X and Z. | [Numeric](tests/digital_process_execution.rs), [four-state](../rspice-core/src/xspice/verilog/tests/wreal4state.rs) |
| Electrical boundaries | Basic and [detail discipline resolution](#discipline-resolution) support merged and split boundaries. | [Resolution](src/connect/tests.rs), [supplies](../rspice-core/tests/veriloga/boundary_supply_derivation.rs) |
| Bias and transient | `.op` settles the coupled circuit at time zero. `.dc` carries discrete state between points unless `RESTART=YES`. `.tran` advances events. | [DC latch](../rspice-core/tests/veriloga/mixed_dc_sweep_state.rs), [bus run](../rspice-cli/tests/veriloga_diagnostics.rs) |
| Small signal | AC, noise, transfer function and sensitivity hold the discrete equilibrium. Exact pole-zero analysis includes stationary `idtmod` away from wraps. Sampled filters and true delays require [separate studies](#pole-zero-studies). | [Held state](../rspice-core/tests/veriloga/mixed_small_signal_held.rs), [poles and zeros](../rspice-core/tests/veriloga/pole_zero_veriloga_rational.rs) |
| AC excitation | `ac_stim` can occur inside an expression such as a table lookup or nonlinear function. The bias sets the slope. The stimulus contributes zero in DC and transient. | [Complex transfers, inline and temporary forms](../rspice-core/tests/veriloga/language_forms.rs), [large-argument derivatives](tests/expression_semantics.rs) |
| Transient noise | White, flicker and tabulated processes support `ddt`, `idt`, bias-independent Laplace dynamics, fixed `absdelay` and sampled `zi_*` filters. Delay and sample histories start from zero. Delays preserve held edges and interpolate continuous signals between accepted points. Sampled filters follow the authored clock and ramp width. Noise can drive `idtmod` across wrap boundaries when its deterministic phase is stationary. Multiple processes sharing one circular slot require direct input gains. | [Noise waveforms](../rspice-core/tests/transient_noise_veriloga.rs) |
| Driven periodic analyses | [Mixed event shooting](#mixed-periodic-solves) checks the analog orbit and linked HDL state together. Harmonic balance accepts independent periodic digital forcing. | [Divider, real-net and spectrum tests](../rspice-core/tests/veriloga/mixed_periodic.rs), [analysis refusals](../rspice-core/tests/veriloga/capability_refusals.rs) |
| Envelope and quasi-periodic analyses | [Runtime analog modules](#runtime-harmonics-and-envelopes) can contribute charges and operator state. Both analyses refuse live digital state and explicit `$abstime` reads. | [Slow-time response and continuation](../rspice-core/tests/veriloga/veriloga_hb/envelope.rs), [two-tone spectra](../rspice-core/tests/veriloga/veriloga_hb/quasi_periodic.rs) |

### Pole-zero studies

Use ordinary `.pz` for continuous rational dynamics. A locally stationary
`idtmod` can contribute an integrator only away from a wrap discontinuity.
For other dynamics, [`Engine::run_pz_study`](../rspice-core/tests/veriloga/pole_zero_veriloga_rational.rs)
provides two explicit choices.

* `PzMethod::Sampled` reports **z-plane** roots for `zi_*` filters on a
  common clock. Keep the requested band below Nyquist. This study refuses
  networks with continuous state.
* `PzMethod::DelayPade` approximates transport delay. Specify the maximum
  frequency and permitted operator error. A bound violation stops the
  study. The bound applies to the delay operator, so check the complete
  circuit's transfer with AC analysis.

### Derivatives and switched gains

`k * ddt(q)` multiplies the derivative by the current gain. Changing `k`
while `q` is constant produces zero current. To integrate a changing
terminal charge, write `ddt(k * q)`. This form also works when `k` varies
continuously.

Some compact models exchange drain and source charges by switching
between fixed weights outside `ddt`. The built-in generator enables terminal
charge routing for these models. To import a model with that convention,
put `(* rspice_terminal_charges *)` before its top-level `module` declaration
or set `CompilerOptions::terminal_charges` when embedding the compiler.
Each eligible contribution then integrates its routed charge across mode
changes. A displayed or saved rate retains its own derivative history.
Routing requires recoverable first-order charges. For other equations,
use explicit derivatives of the terminal charges.

### Runtime harmonics and envelopes

Harmonic balance accepts memoryless equations, charges, `ddt`, `idt` with
an initial condition, fixed `absdelay` and rational Laplace filters with
no pole at the origin. Quasi-periodic analysis evaluates the operators
at the signed combinations of the tones. An integral input must have zero
mean on the orbit. Only single-period harmonic balance can sample a
periodic `$abstime` expression.

Envelope analysis advances charge, derivative and integral history on the
slow grid. It can also carry a Laplace filter with at most one observable
state. Higher-order filters and delayed waveform history need another
analysis. These spectral methods reject variables carried implicitly
between evaluations, sampled filters, wrapped integration, ramps and
event detection. Use transient analysis to follow those histories.
The [engine checks each instance](../rspice-core/src/engine/analysis_capability.rs)
against the requested analysis.

### Mixed periodic solves

For a driven PSS analysis, use the frequency of the complete circuit's orbit.
A divide-by-two output requires half the clock frequency. The period must
span a whole number of linked HDL ticks. Event shooting chooses a quiet
phase, restores the accepted transient image for each trial and solves for
the analog coordinates. It compares four-state values, real nets, drivers,
suspended processes and queued updates one period apart. Future events
are compared in ticks relative to each boundary, preserving same-tick
order. A slow pending one-shot can therefore prevent closure even if the
observed output has already settled.

The inserted fixed-supply D/A converter may switch instantly. Nonzero
bridge delay or ramps, timing checks, `absdelta`, `absdelay`, absolute
time reads and external effects require a transient run. The mixed
shooting map carries the histories of `idt`, `idtmod`, `laplace_*` and
`zi_*`; a `zi_*` filter must take a whole number of samples in the period.
Ordinary small-signal analyses still hold the digital equilibrium.

Single-tone harmonic balance can use an independent digital drive.
RSpice compares the complete linked digital state at the first two
period boundaries and records the changes between them. It integrates
held D/A currents and independent current and charge stimuli at the
actual edge times. Differentiating held charge in the frequency domain
captures impulses at the period seam. The HB solver evaluates voltage-dependent
currents and charges at its collocation points. Feedback from the analog
circuit into the digital schedule, changes in D/A conductance and
analog histories outside this formulation require coupled simulation.
Periodic small-signal and noise analysis of the live scheduler remain
unsupported.

### Embedding generated models

When defaults read temperature, thermal voltage, multiplicity or port
connectivity, the generated state module exposes `ParameterContext`. Pass
the run's values to `Instance::try_new_with_parameter_context` before range
validation. The ordinary constructor assumes 300.15 K, the runtime's default
k/q, unit multiplicity and all ports connected. Use `set_parameter_context`
to refresh dependent defaults atomically when these settings change.
Bounds and equation tolerances can use a parameter that captures a query.

Use the [generated filter and timing checks](tests/canonical_device/filter_host.rs)
as a host example. Schedule the time returned by `next_filter_event_time`.
For a known `transition` input step, pass its time to
`set_transition_input_step_origin`
and use `transition_corner_refinement_time` to retry missed corners.
Retain accepted filter and ramp history across retries and restarts.

Generated [analog task callbacks](tests/canonical_device/tasks.rs) require
a host to call `dispatch_accepted_analog_tasks` and honor its returned status.
See the [host contract](../rspice-veriloga-runtime/README.md#generated-control-and-file-tasks).
`$stop` requests termination. `$fatal` also fails the batch, even with
diagnostic level zero. For `$fopen`, `$fwrite`, `$fdisplay`, `$fstrobe`,
`$fmonitor`, `$fflush` and `$fclose`, supply an [`AnalogFileTable`](../rspice-veriloga-runtime/src/analog_files.rs)
before initialization or restore. Save file state after accepted delivery.
Use [runtime execution](../rspice-core/tests/veriloga_system_tasks.rs) for
`$debug`, `$fdebug`, `$fscanf`, `$fgets` and the other calls that read a
file or a string, random draws or plusarg queries.

### Building a component

For an HDL header, the compiler searches beside the including file first,
then `-I` directories in command order relative to the working directory,
then `[paths].veriloga_includes` relative to the config file, then the
[built-in standard headers](src/stdlib.rs). Use the same roots for
`compile-va`, `check` and `run`. Virtual projects resolve files inside the
bundle. The [worked example](../../README.md#verilog-ams) uses a separate
header to connect two three-bit buses.

In [Import Verilog-A/AMS](../rspice-app-code/src/workbench/documents/source_editing/veriloga/import.rs),
choose a source folder containing both the module and its headers on
desktop. In a browser, use **Locate** for missing files. Set include
folders and macros before **Read modules**. Review dependencies and the selected modules
before **Create cells**. Use [Build settings](../rspice-app-code/src/workbench/app/dialogs/veriloga_build_settings.rs)
to change the entry module and preprocessor settings later.

A [symbol](../rspice-app/src/feature_tests/code/veriloga_interface.rs)
can show a single bus pin for several conductors. Check bit order and use
**Update symbol** if a hand-edited symbol has drifted. The schematic editor
[reserves `m` for multiplicity](../rspice-design/src/library/metadata.rs),
including aliases. Choose a different name for a model parameter.
For schematic pins, expose each port once with its own name. Use a bus
for related bits and select them inside the module. Structural digital
instances can also use [non-ANSI mappings](#digital-declarations-and-timing).

Converter levels depend on the circuit. An explicit connect rule can set
`vsup`. To use 1.8 V for the deck's default converters, set `.param vcc=1.8`
as in [rotate.cir](../../tests/verilog/ams/examples/rotate.cir). Without
either setting, the builder looks for a supply reachable through the passive
network of each boundary. It reports a 3.3 V fallback when none reaches the
node and rejects ambiguous rails. The built-in `a2d` switches at half the
supply. For strong logic levels `d2a` drives ground or the supply through 20 Ω.

### Solver tolerances

The [engine defaults](../rspice-core-base/src/constants.rs) are `RELTOL=1e-3`,
`VNTOL=1e-6` V, current tolerance `1e-12` A and `CHGTOL=1e-14` C. These are
solver settings. The [transition and Laplace examples](tests/route_parity.rs)
use the default time-step controls. An optional fifth `transition` argument
sets a [corner tolerance in seconds](tests/transition_tolerance.rs). It must
be a finite nonnegative constant and may depend on parameters. Future
corners are scheduled exactly. If a discrete change reveals a corner inside
the first trial after its tick, an explicit tolerance requests a retry when
that trial overshoots by more than the tolerance. Zero requests exact
placement. Omitting it keeps the default step controls. Digital ticks keep
their original times.

The fourth argument to `laplace_nd`, `laplace_np`, `laplace_zd` or `laplace_zp`
sets an absolute tolerance in filter output units. For example,
`laplace_nd(V(in), '{1}, '{1, 1u}, Voltage)` uses the `Voltage` nature's
`abstol` in volts. A finite positive constant, including a parameter expression,
also works. Values that change during simulation are rejected.

Adaptive transient steps compare the estimated local error in the dynamic
output `Cx` with `abstol + reltol * max(|Cx_new|, |Cx_previous|)`. A tighter
tolerance can shorten the step. Direct feedthrough contributes no integration
error, so a pure gain validates the argument and adds no step limit. Omitting
it preserves the default controls. The [low-pass test](../rspice-core/tests/veriloga/language_forms.rs)
compares loose and tight step responses and checks that AC gain is unchanged.

A [filter with a pole at the origin](../rspice-core/tests/veriloga/veriloga_dc_lifecycle.rs)
needs feedback to determine its DC output. An open-loop integrator can
fail the operating point even with zero input. [Harmonic balance](../rspice-core/tests/veriloga/veriloga_hb.rs)
excludes filters with a pole at the origin.

An implicit `@*` waits for changes in the guarded statement's read set.
With no reads, the process remains suspended. An explicit `@()` is a
syntax error.

The default compiler follows IEEE 1364 section 9.3 for procedural
overrides. Set `CompilerOptions::icarus_extensions` or
`HdlTestbenchOptions::icarus_extensions` to allow constant bit and part
selections of variables. Each bit keeps its own procedural assignment and
force owner, including through checkpoint restore. Memory variables remain
ineligible. A force may name a constant word of a net array.

A `fork ... join` in an automatic task shares its arguments and local
storage across branches of that call. A recursive or concurrent call gets
a separate frame. Local named events, real changes, and selected array
elements can wake a waiting branch. Checkpoint restore reconnects those
subscriptions to the suspended call. Automatic variables still reject
nonblocking assignments.

Static routine memories persist across calls. Automatic and constant
function memories use per-call storage. Each unpacked declaration supports
up to 65,536 elements. An invalid coordinate leaves writes ineffective
and reads as X for integral words or zero for real words.

Routine and named-block parameters bind in declaration order. A local
declaration can shadow a module parameter for subsequent expressions.
Use `defparam` for an overridable scoped parameter. Ordered module port
overrides cannot target it.

### Digital delays

A continuous assignment, gate or individual logic net may use variable
delays. For example, `assign #(rise, fall) y = d;` reads the delay operands
when the drive changes. A change to `rise` alone leaves the pending edge at
its original time. A net's own delay is a second inertial stage and samples
its delay when the resolved input changes. Each stage rounds to the declaring
module's precision. A checkpoint preserves the already selected arrival tick.

A real driver accepts one delay, as in `assign #2 r = gain * input_value;`.
It preserves the real payload through the pending queue. Separate rise,
fall and turn-off values require a logic driver.

### SDF annotation

`initial $sdf_annotate("cell.sdf", u1, , "binding.log", "MAXIMUM");`
applies delays relative to instance `u1`. Omitting the instance selects
the calling scope. The optional log records matched instances and file
locations. A missing file, invalid header, unsupported record or unmatched
target fails the call before it changes any timing. Later calls build on
earlier calls. Events already scheduled keep their delivery times. Restart
checks the annotated scope, file contents and selection controls.

The [reader](../rspice-core/src/xspice/verilog/host/sdf/reader.rs) accepts a
subset of SDF 2.1, 3.0 and 4.0 with `/` or `.` hierarchy separators.

- `ABSOLUTE` and `INCREMENT` apply to `IOPATH`, `PORT` and `INTERCONNECT`.
  Paths support edge qualifiers, `COND` on a scalar pin or `PIN == 1'b1`,
  `CONDELSE` and `PATHPULSE` limits. Nested conditions are unsupported.
  Decimal delays round to the design clock after scaling.
- `TIMINGCHECK` binds to existing `specify` checks and their notifiers.
  Supported records are `SETUP`, `HOLD`, `SETUPHOLD`, `RECOVERY`, `REMOVAL`,
  `RECREM`, `SKEW`, `WIDTH`, `PERIOD` and `NOCHANGE`. Use scalar event pins
  without SDF check conditions.
- Arguments five through seven override `MTM_SPEC`, `SCALE_FACTORS` and
  `SCALE_TYPE` in the optional third-argument configuration file. Use
  assignments such as `MTM_SPEC = TYPICAL;` and `SCALE_FACTORS = 1:1:0.5;`.
  The default uses the run's delay corner and `FROM_MTM`. A fixed source
  such as `FROM_MAXIMUM` takes that column with the selected corner's factor.

Relative filenames use the HDL run directory. Prepared projects and browser
workers need literal SDF and configuration filenames so the input files
travel with the run. A dynamic filename requires a direct HDL run.

### Discipline resolution

The default `basic` mode resolves structural wires from their children.
Use `.options discipline_resolution=detail` to propagate continuous domains
down the hierarchy before choosing converters (Verilog-AMS 2.4 §7.4.4).
Explicit disciplines and digital behavior still define the boundary.

* On a single independent source, `.va "top.vams" module=top discipline_resolution=detail`
  overrides the deck setting. Like a source with its own macros, it compiles alone.
* Set `discipline_resolution = "detail"` at the top of a project build profile,
  pass `--discipline-resolution detail` to `compile-va`, or set
  `CompilerOptions::discipline_resolution` to `connect::ResolutionMode::Detail`.
* To inspect a fresh elaboration, set `RSPICE_VERILOGA_PHASE_TRACE=1`.
  The trace reports segment domains and disciplines, converter names, directions,
  insertion modes and the ports they connect.

### Discrete mathematical expressions and real nets

The shared Verilog-AMS frontend for `.v`, `.va` and `.vams` accepts the
traditional mathematical names in Verilog-AMS 2.4 §4.3 in discrete code.
`abs`, `min` and `max` keep integral operands in the four-state domain.
An explicitly declared function wins over the corresponding built-in.
In a SystemVerilog file, use system functions such as `$sqrt`.

At module scope the Verilog-AMS frontend also accepts the Icarus extensions
`reg real` for a discrete variable and `wire real` for a single-driver
`wreal`. Use `real` and `wreal` for portable Verilog-AMS. Use a user-defined
nettype of real data in the SystemVerilog subset. A real declaration cannot
supply a packed range or a drive strength.

### Packed values at real conversions

A packed integer constant expression keeps its width before conversion to
real. For example, `2.5 + (8'd255 + 8'd2)` gives `3.5`. Assignment to an
integer supplies a wider context, so `integer i; i=8'd255+8'd2;` stores 257.

In a continuous expression a live packed signal of up to 31 bits reads as
a zero-extended integer, even for signed declarations (Verilog-AMS 2.4
Table 7-1). If an eight-bit signal `data` holds `8'hff`, then `data+8'd2`
gives 257. For wider signals RSpice extends this rule by reading the signal
as a real, honoring its declared signedness with binary64 rounding.
See [packed arithmetic tests](tests/analog_control_flow.rs).

### Four-state case comparisons

The shared Verilog-AMS frontend accepts SystemVerilog unbased fills
(`'0`, `'1`, `'x`, `'z`) as an extension in `.va` and `.vams`.
In `===`, `!==` and exact `case`, a fill repeats its bit across the comparison
width. For example, `4'b1111 === '1` is true and `4'b1111 === 1'b1` is false.
This extension does not enable SystemVerilog grammar in Verilog-AMS files.
The `.sv` subset supports digital comparisons and excludes analog blocks.

Analog code can compare four-state storage and constant bit or part selects,
including constant selections of memory words. Other executed numeric reads
of X or Z remain errors. See [the mixed comparisons](tests/analog_control_flow.rs)
and [the digital controls](tests/digital_process_execution.rs).

### Four-state real nets

Declare `wreal4state bus;` to select the
[Xcelium 22.09 fourstate resolution rules, p. 206](https://wyz569.github.io/virtuoso/doc/ams_dms_simug/ams_dms_simug.pdf#page=206).
Use `` `wrealZState `` to release a driver and `` `wrealXState `` to drive an
unknown. Plain `wreal` retains its zero initial value.

| Active drivers after ignoring Z | Resolved state |
| --- | --- |
| None, including an undriven net | Z |
| One number or several equal numbers, including signed zeros | The number |
| Distinct numbers or any X | X |

More than one active driver emits a warning even when the values agree.
The built-in electrical converters open the output for Z and diagnose X.
A non-finite numerical result remains a numerical failure, including during
contention. An electrical converter reports it separately from X.
An executed numeric read from an analog expression needs a driven number.
In discrete expressions, compare a tag with `==` or `!=`, for example
`` bus == `wrealZState ``. The case operators `===` and `!==` require
integral operands. See [real-net comparisons](tests/digital_process_execution/routines.rs).

`.esave` and `$dumpvars` pair the real trace with a logic trace named
`bus$state`. An extra `$` is appended until the name is free. The numeric
trace is valid only when the companion is `1`. While the companion reads
`x` or `z`, a viewer may still show the last number. Keep both traces when
exporting or importing waveforms. A real column alone cannot recover X/Z.
The `$dumpvars` companion uses `0` for a numerical failure because VCD
cannot store NaN or infinity. This code does not retain their bit patterns.

## Language support

The 2023 math functions `expm1(x)` and `ln1p(x)` and their dollar-prefixed
forms use dedicated kernels in analog and digital expressions. Use them
when subtracting one from an exponential or adding a small value to one
would lose precision. The derivative of `expm1(x)` uses `exp(x)` even when
the function value rounds to −1. The logarithm uses the spelling `ln1p`.
For a base-two exponential, use `pow(2.0, x)`. The `exp2` extension is unsupported.

Use digits on both sides of a decimal point in HDL, for example `0.5` and
`12.0`. The [lexer](src/lexer.rs) rejects `.5` and `12.`. Deeply nested
source can exceed the compiler stack budget (`VA-INPUT-NESTING`).
Some restrictions depend on the selected backend, circuit or analysis.
See the [capability matrix](#capability-matrix).

- **Analog operators**: `ddt`, `idt`, `idtmod`, `ddx`, `limexp`, `absdelay`,
  `transition`, `slew`, `laplace_zp/zd/np/nd`, `zi_nd/zp/zd/np`,
  `last_crossing`, `$limit`, `$table_model`. The `zi_*` sample periods may
  depend on scalar parameters and freeze per instance when its parameters
  resolve. The `laplace_*` coefficient and root vectors may be written with
  literals, parameters, localparams, a parameter array, or a variable that
  holds an expression of those (one assigned on every evaluation, before the
  filter, from parameters only, as `fp = gbw / gain`): each instance gets the
  filter its own parameter values describe (an instance that changes one
  compiles its own specialization); a coefficient that reads any other
  variable or a probe is refused by name. A filter vector, a parameter array's
  default, an array variable's initializer and an instance's array override
  may be written as a brace list `{...}`, the Verilog-AMS 2.2 spelling Spectre
  still accepts, as well as `'{...}`. `ddt`, `idt` and `idtmod` take their
  optional absolute tolerance or nature operand (a positive constant, or a nature or
  its access function); it is advisory, since these operators are companion
  evaluations with no state unknown of their own for it to converge. The
  `idt` assert may change during the run: while it is nonzero the output is
  the initial condition, and once it is released the integral restarts from
  the value the initial condition had then. The assert is read at time
  points, so the integral restarts from the last point at which it held: a
  release between two points counts the step from the earlier one (an
  assert a `cross` or `timer` event sets lands on the event's point). The
  integration
  rule for `ddt`/`idt` is not a compile-time choice: the engine supplies companion coefficients per
  timestep, so one compiled model runs under backward Euler or
  Gear-2/trapezoidal.
- **`limexp`**. New external deck sources, `rspice compile-va` and the Rust
  API's `CompilerOptions::for_external_source()` now default to strict mode.
  Newton iterations limit the updates until the true exponential and its
  slope can be accepted. Strict calls must run on every Newton iteration.
  Parameter defaults and range bounds are evaluated before iteration, so
  strict mode rejects `limexp` there. Use `exp` for an ordinary exponential.
  To reproduce prior unversioned decks, add `.options limexp=legacy` and use
  `compile-va --limexp legacy`. This mode uses `exp(x)` through 80 and its
  tangent `exp(80) * (x - 79)` above 80. Versioned project artifacts retain
  their compiled mode. An explicit incompatible option requires recompiling
  the source. The low-level `CompilerOptions::default()` and shipped generated
  models keep legacy behavior. At 81 the normalized current
  `limexp(81)/exp(81)` is about 0.735759 in legacy mode and 1 in strict mode.
  See [bias, AC and retry tests](tests/limexp_strict.rs).
- **Limiting**: `$limit(probe, selector, args)` takes an analog function or a
  built-in limiter by name: ngspice's `"pnjlim"`, `"fetlim"`, `"limvds"` and
  `"limitlog"` (the `devsup.c` functions iterate for iterate, except that
  `limitlog` leaves a NaN temperature NaN), and Xyce's `"pnjlim_new"`,
  `"dummy"` and their `typed` forms with a trailing polarity. Any other
  selector is refused by name. `$limit(probe)` and `$limit(probe, step)` use
  RSpice's own per-iteration step limiter.
- **Tables**. [`$table_model(x, y, "data.tbl", "1C,3L;2")`](tests/table_multidimensional.rs)
  interpolates the second output column. Inputs run from the outermost to
  the innermost dimension. Inner sample grids may differ between isolines.
  Files resolve relative to the call's source through the source provider.
  Use one row per line, with spaces or commas between numbers and `#` or
  `!` for comments. An inline string can also separate rows with `;`.
  Other sources include literal or parameter arrays, array variables with
  provable first-call contents and single-input inline x/y pairs. Variable
  arrays can be initialized by declarations, unconditional assignments or
  `@(initial_step)`. Signal-dependent initialization is refused.
  The limits are 16 dimensions, 1,048,576 rows and 8,388,608 numeric cells,
  subject to source and array limits.
  The optional controls follow Verilog-AMS 2.4 §9.21. For each input choose
  `1` linear (default), `2` quadratic spline, `3` cubic spline or `D` nearest,
  then `C` clamp, `L` linear extension (default) or `E` out-of-range error.
  One extrapolation character covers both ends. Two select lower and upper
  ends separately. `I` skips a data column. Nested `ddx` uses the same active
  [spline segment](tests/table_higher_derivatives.rs) as the value.
- **Noise**: `white_noise`, `flicker_noise`, `noise_table`, `noise_table_log`,
  injected into `.noise` with amplitude scaling and mode gating. Distinct
  processes are uncorrelated; reusing one process through an assigned
  expression preserves coherent contributions, including cancellation. The
  trailing name argument supplies the display label. The [spectrum tests](tests/noise_spectra.rs)
  cover literal pairs, parameter arrays and measured data files. A file has
  two columns per line, frequency in Hz and power density, separated by
  whitespace or a comma. Both columns must be finite and nonnegative,
  and strictly positive for log interpolation. Rows may be out of order.
  Each frequency must be unique. Values outside the table hold the nearest
  endpoint. The source provider searches beside the call and then in the
  header search paths. It seals file bytes with the model for worker replay.
- **AC stimulus**: `ac_stim([analysis [, mag [, phase]]])` is zero in every
  large-signal analysis. In an `.ac` sweep it drives magnitude `mag` (default
  1) at `phase` radians (default 0) when its analysis is "ac", the default;
  any other analysis name makes it zero. It reaches the circuit through the
  operators around it, as a noise source does, and never enters `.noise`.
- **Indirect contributions**: `V(x): lhs == rhs` as constraint rows on a branch
  unknown, one per source, with analysis-constant control flow and an access
  function (optionally under `ddt`, `idt` or `idtmod`) on the left side.
- **System functions**: `$temperature`, `$vt`, `$thermal_vt`, `$abstime`,
  `$realtime`, `$simparam`, [`$simparam$str`](tests/analysis_queries.rs)
  (`"module"` for the enclosing module or `"instance"` for the hierarchical
  instance name), `$param_given`, `$port_connected`, `$mfactor`
  (with automatic multiplicity scaling), `$bound_step`, `$discontinuity`, and
  the `analysis()` query. AC and noise operating points expose `static`;
  transient ones expose `tran`, `ic` and `static`. An unknown query name
  evaluates false.
- **Data** includes [array variables](tests/array_vars.rs) with compile-time
  and runtime indexing, multidimensional elements and their derivatives,
  parameters with dependent
  defaults, [multiple ranges and exclusions](../rspice-cli/tests/compile_va.rs),
  localparams, `aliasparam`, attribute
  instances (`(* desc, units *)`), string parameters (with `from '{"a", "b"}`
  and `exclude` value sets, checked per instance).
- **Paramsets**: `paramset`/`endparamset` read as the module they stand for, with
  the instance setting exactly the paramset's parameters; same-named paramsets
  are selected per instance by the rules of LRM 2.4 section 6.4.2.
- **Structure**: internal nodes, named branches, scalar ground nets, user
  disciplines beyond electrical, ANSI and non-ANSI port styles. Ground
  qualifiers inherit the declared discipline (`thermal g; ground g;`) and typed
  grounds (`ground thermal g;`) are accepted; the shorthand `ground g;`
  defaults to electrical. Derived natures retain their ancestry, tolerance,
  units and calculus relationships. An analog net bus on a port takes one deck
  node per member, leading index first.
- **Control flow** includes `if`/`else`, `case`, `for`, `while` and `repeat`,
  elaboration-time genvar loops and the event controls `initial_step`,
  `final_step`, `cross`, `above` and `timer`.
- **Library maps and configurations** (IEEE 1364-2005 clause 13):
  `.options hdl_libmap="lib.map"` reads a map relative to the deck, with
  wildcard library paths, nested `include`, and `config` blocks; a deck selects
  a configuration with `module=<config>` as it selects a module, and `%l`
  prints the bound `library.cell`. Binding runs right after parsing and leaves
  an ordinary module set. Hierarchical configurations, several design cells in
  one configuration, empty liblists and a library's `-incdir` are refused by
  name.
- **Functions**: user-defined analog functions, inlined, including
  `output`/`inout` arguments, and the built-in math set (`abs`, `sqrt`, `exp`,
  `ln`, `log`, `log10`, trig and hyperbolic functions with their inverses,
  `floor`, `ceil`, `pow`, `hypot`, `atan2`, `min`, `max`).

### Switch branches and loops

For each evaluation, a source branch with no executed contribution is
open. Executing `V(sw)<+0` enforces zero volts. Contributions of one kind
add, and executing a contribution of the opposite kind replaces the previous
total. Skipping a conditional write preserves any earlier contribution in
that evaluation. Try the [two-point DC sweep](../rspice-cli/README.md#checking-an-ideal-relay).

Named branches remain independent even across the same terminals. For an
unnamed branch, reversing the two terminals reverses the reference sign.
Use `I(name)` to measure the current of a particular named branch.

**Parallel noise sources.** In DC and AC, `white_noise` returns zero.
Writing `I(di,d)<+white_noise(power,"Rd");` after `V(d,di)<+0;` replaces
the short with a zero-current source. The terminal order does not change
the identity of the unnamed branch. During a noise analysis the flow
source injects noise into the now open branch. To preserve the short,
declare `branch(di,d) rd_noise;` and write `I(rd_noise)<+white_noise(power,"Rd");`.
The compiler reports `VA-SEM-NOISE-REPLACES-POTENTIAL` with both source
locations when an unconditional noise current replaces a voltage on an
unnamed branch.
See [Verilog-AMS 2023 §§4.6.4, 5.4.1 and 5.6.1.3](https://accellera.org/images/downloads/standards/v-ams/VAMS-LRM-2023.pdf)
and the [DC, AC and noise checks](../rspice-core/tests/veriloga/branch_sources.rs).

In a runtime loop, each contribution needs a fixed target. For a given
branch, use only potential contributions or only flow contributions in
that loop. A loop with zero iterations or no matching guards leaves
the branch untouched. Use a genvar loop to select a different branch
per iteration or to unroll analog operators. A runtime loop cannot feed
a `ddx` result back into its own operand.

### Mixed event controls

Inside an analog block, `@(posedge clk[0])` detects a rising bit and
`@(posedge (data[0] && data[1]))` detects a rising logical result.
`@(data[pick])` observes changes in the selected value, including changes
caused by a new index. A write to an unrelated bit leaves it unchanged.
An event-assigned variable holds its value until the next event.
Use `@(r)` for a discrete real value change. Edge qualifiers require
integral values. Computed digital controls must be free of side effects.
A control such as `@(posedge selected(1'b0))` also tracks digital signals
read by the function and its callees, even when all arguments are constant.
Use pure automatic functions with input arguments and acyclic control flow.
A default-static function can also be used if it has no local storage beyond
its arguments and result, no hierarchical access to that storage, and it
assigns its entire result on every path before reading it or returning.
Recursion, host effects and writes to shared signals are refused. For
stateful code, compute the value in a digital process and observe its
output signal. `@($time ^ data)` has no subscription for clock changes.
Use `@(data)` to observe signal changes or `@(timer(1p,1p))` to schedule
periodic sampling. [CLI checks](../rspice-cli/tests/compile_va.rs) exercise
this distinction at executable construction.

An explicit digital edge samples its operands when the current Active
queue settles. A blocking write is visible at that point. A nonblocking
update scheduled for later in the tick is visible to a subsequent edge.
Separate Active rounds at the same time can therefore produce distinct
samples. A rejected step restores the pending edges and held output.
At a coincident timer or crossing, an Active callback sees the state
before the independent analog detector settles. A control that combines
both triggers with `or` runs once for the coincident event. Ordinary
random draws, prints and file writes are not repeated for each callback.
The [mixed-signal fixtures](../rspice-core/tests/veriloga/analog_event_subscriptions.rs)
exercise this behavior with a resistive divider and computed edges.

### Analog functions and conversions

The [relay](../rspice-cli/README.md#checking-an-ideal-relay) uses
`real slots[0:1];` and `slots[k]=x;` in an analog function. Each call
has private storage. Indexed reads and writes carry the element's
derivative through the call. [Function array tests](tests/array_vars.rs)
cover runtime indices, descending bounds, and errors for constant
out-of-range indices, contributions and `ddt` in a function.
Keep calls with `output` or `inout` arguments out of conditional
expressions and other contexts that require freedom from side effects.

| Expression | Result |
| :--- | :--- |
| `$rtoi(-2.8)` | −2, truncated toward zero. Ordinary assignment of −2.8 to an `integer` gives −3, rounding to nearest with ties away from zero. |
| `$itor(3)/2` | 1.5. The function converts a signed 32-bit integer to real before division. |
| `abs(-3)/2` | 1. Integral arguments keep `abs`, `min` and `max` integral. Use `2.0` as the divisor for 1.5. |
| `$clog2(9)` | 4. The integral operand is interpreted as unsigned at its width. Zero and one both return zero. |

There is no built-in `round()`. Choose the conversion appropriate to
the required rounding rule or define a function. See [conversion tests](tests/expression_semantics.rs)
and [wide digital operands](../rspice-core/tests/veriloga/analog_change_events.rs).

Parameter defaults can guard integer operations with `?:`, `&&` and `||`.
For example, `parameter integer n=0, k=n ? 12/n : 0;` gives zero at the
default and four when `n` is overridden to three. Both arms must be valid
expressions. The selected path determines arithmetic errors.

At equal arguments, `min` and `max` take the slope of the second argument.
At zero, `abs(x)` takes the slope of `-x`. A `ddx` voltage direction
needs distinct endpoints. A finite value can still have an unrepresentable
derivative, in which case the solver rejects the stamp before publishing
any entries. See [derivative checks](tests/scaled_derivatives.rs).

Ground terminals in the containing circuit. Ground declarations on module
ports are rejected. Pre-simulation initializers reject `$stop` and `$error`,
including in called functions and constant-folded branches.

For a packed integral expression, `$itor` preserves the operand's width
and signedness. For example, `$itor(32'hffffffff)` yields 4294967295.
Assigning the same bits to a signed 32-bit `integer` first gives −1.
The assignment also truncates wider operands. Use this explicit step
when matching a simulator that converts through a 32-bit integer.

An ambiguous four-state condition with real alternatives yields 0.0,
including when both alternatives have the same nonzero value (IEEE
1364-2005 §5.1.13). Icarus 13 preserves equal arms in this case. The
[digital tests](tests/digital_process_execution.rs) cover unknown
selectors in folded expressions, procedural evaluation and real nets.

### Digital declarations and timing

Set `verilog_mode` in [`HdlTestbenchOptions`](../rspice-core/src/xspice/verilog.rs)
for IEEE 1364-2005 keywords in standalone testbenches. Named `.sv` and
`.svh` files select the supported SystemVerilog-2017 subset. For designs
using SystemVerilog in `.v` files, set `source_language` to
`Some(SourceLanguage::SystemVerilog)` to override the base dialect.
The plain Verilog mode permits
`timer` and `connect` as ordinary identifiers. A function in this mode
requires at least one input port, even when it has parameters. The separate
`icarus_extensions` switch permits constant selected targets for procedural
variable overrides and, in plain Verilog, redundant routine terminators.
The [Icarus selection](../../tests/verilog/ivtest-review.md) specifies the
mode used for each group.

* SystemVerilog `logic` module variables retain X and Z, packed bounds
  and signedness. `input logic` and `inout logic` are net ports.
  `output logic` declares a variable. Each bit of a `logic` or `integer`
  variable can have one continuous driver or procedural writes such as
  `always @(posedge clk) q <= d;`. The two kinds of writes cannot overlap.
  Use `wire logic` or `output wire logic` to resolve multiple drivers.
  Two-state `bit` and explicit `input var` ports are also supported.
* [`always_comb` and `always_latch`](tests/digital_process_execution/systemverilog.rs)
  run once at time zero and then on changes to their inferred inputs.
  Use [`always_ff`](tests/sv_processes.rs) with one event control, such as
  `@(posedge clk or negedge reset_n)`. Keep writes to each destination
  in one process. A declaration initializer precedes the processes.
  An `initial` block writing the same bits counts as another writer.
* An [integral `const` variable](tests/sv_processes.rs) takes its value
  from its declaration. A package, compilation unit or module can declare
  `const logic [7:0] mask = 8'hf0;`. Use `P::mask` or `import P::mask;`
  for a package member. Use `localparam` for widths and generate conditions.
  In a block, `const static int bias = 7;` initializes once before processes
  start. `const automatic int sample = input_code;` captures the current
  value on each entry. Locals in an automatic task or function default to
  automatic. Explicit static locals in automatic routines are unsupported.
* A [packed typedef or type parameter](tests/sv_ports/type_parameters.rs)
  can have multiple dimensions. For example, in
  `module lane #(type T=logic [1:0][7:0])(output T q='0);`, `q[1]` is
  the high byte. Passing `.T(bit [0:3][3:0])` makes `q[1]` the second
  nibble from the left. The same bounds apply to `$bits` and `$dimensions`
  in each instance. Ports, value parameters, module variables and routine
  locals can add outer dimensions to a named integral type. For instance,
  given `typedef logic signed [3:0] digit;` and `typedef digit [1:0] pair;`,
  `pair q;` declares two digits. Assigning `q[1]` to an eight-bit destination
  sign-extends the high digit. The slice `q[1:1]` zero-extends it. Routine
  arguments, function results and user-defined nettypes require flat types.
* [Array queries](tests/sv_expression_typing/queries.rs) inspect the type
  without reading the elements. For `logic [2:1][6:3] mem[0:3];`,
  `$bits(mem[1:2])` is 16 and `$dimensions(mem[i++ +: 2])` is 3.
  The query leaves `i` unchanged. With `bit [2:1][7:4] a, b;`,
  `$left(sel ? a : b)` is 2 for a `bit` selector. A `logic` selector
  can introduce X, so the result has range `[7:0]` and the query returns 7.
* A [packed parameter](tests/sv_expression_typing/packed_dimensions.rs)
  can declare its axes directly. In
  `localparam logic [0:1][3:0] P = '{2'h3, 6'h15};`, each element is
  converted to four bits. `P[0]` is 3, `P[1]` is 5 and `P` is `8'h35`.
  The concatenation `{2'h3, 6'h15}` keeps the two original widths and
  gives `8'hd5`. In an instance override the child sets the row widths
  and the parent supplies the values. Packed vectors and arrays in modules,
  procedural blocks and routines accept positional patterns, replication
  and a single `default` key. Numeric index keys are unsupported.
  A typedef or a [type parameter](tests/sv_ports/type_parameters.rs)
  can supply the dimensions. With `typedef logic [3:0] nibble_t;`,
  both `nibble_t'{1,0,1,1}` and `nibble_t'('{1,0,1,1})` yield `4'hb`,
  including in a generate condition. A one-element pattern such as
  `'{1}` needs a declared axis such as `logic [0:0]`. A scalar
  `logic` has no axis.
* A [packed array field](tests/sv_expression_typing/records.rs) keeps its
  axes inside a packed struct or union. With
  `typedef struct packed {logic [1:0][7:0] data; logic valid;} packet_t;`,
  `p.data[0]` selects bits 8 through 1 of a `packet_t p`. A partial write
  to this row cannot change `p.valid` or the other byte. The field also
  accepts a named packed element type, as in `byte_t [1:0] data;`.
  The nested pattern `p='{data:'{1,5}, valid:1};` assigns `8'h01`
  to `p.data[1]`, `8'h05` to `p.data[0]` and `1'b1` to `p.valid`.
* [Enum methods](tests/sv_expression_typing.rs) use declaration order.
  With `typedef enum {IDLE=3, RUN=0, DONE=1} state_t; state_t s;`,
  `s.first()` gives `IDLE`, `s.last()` gives `DONE` and `s.num()` gives 3.
  These calls work on scalar enum objects even before assignment.
  `logic flags[s.num()];` has indices 0 through 2. An encoding such as
  `IDLE` can fall outside that range. With `s = RUN;`, `s.next()` returns
  `DONE` and `s.prev(2)` wraps to `DONE`. Neither changes `s`. Assign
  `s = s.next();` to advance it. An unlisted encoding gives the type's
  default value (X for four-state, zero for two-state).
  Receivers include packed struct fields and individually indexed
  elements of one-dimensional fixed arrays. Call each method on a
  named value. Chaining calls and the string-valued `name()` are unsupported.
* [Nested packed declarations](tests/sv_expression_typing/records.rs)
  can be anonymous. In `struct packed {logic tag; struct packed {byte a; byte b;} data;} word;`,
  `word.tag` occupies bit 16, `word.data.a` occupies bits 15 through 8,
  and `word.data.b` occupies bits 7 through 0. Packed union views must
  have equal widths.
* [Single-precision conversions](tests/sv_expression_typing/shortreal.rs)
  let a model exchange IEEE 754 binary32 data with a 32-bit bus.
  `$bitstoshortreal(32'h3fc00000)` gives 1.5 and
  `$shortrealtobits(1.5)` gives `32'h3fc00000`. X and Z input bits
  become zero. Arithmetic on these single-precision results rounds at
  each operation unless a real operand or real context promotes it.
  Use `real` for storage. Explicit `shortreal` declarations are unsupported.
* [Real casts](tests/sv_expression_typing.rs) convert an expression at
  its own width and signedness. For example, `real'(32'hffffffff)` gives
  4294967295.0, `real'(3)/2` gives 1.5 and `real'(3/2)` gives 1.0.
  `realtime'(x)` uses the same conversion as `real'(x)`. X and Z bits contribute zero.
* [Fixed unpacked typedefs](tests/sv_arrays.rs) keep their own dimensions
  after those on the variable. In `typedef bit [3:0] row[2]; row bank[3];`,
  `bank` contains three rows of two nibbles. `$bits(bank)` is 24 and
  `$bits(bank[i +: 2])` is 16. Fixed-size slice queries need no runtime
  read of `i` or `bank`. Use individual elements to read slice values.
* [Fixed integral array parameters](tests/sv_expression_typing/packed_dimensions.rs)
  can supply a whole memory. With `localparam logic [3:0] P[2:1]='{3,5};`
  and `logic [3:0] data[2]=P;`, `data[0]` starts at 3. Later writes to
  `data` leave `P` unchanged. A child can take `.TABLE(P)` when each
  unpacked extent, element width, signedness and state domain matches.
  Index directions may differ. Use `'{default:'0}` to fill every element.
* In a fixed array assignment `data = pick ? a : b;`, RSpice evaluates
  `pick` once. If its truth value is unknown, each equal outer element
  survives. A difference or an indeterminate comparison defaults the whole
  element to X for four-state data or zero for two-state or real data.
  For a two-dimensional array, that element is an entire row.
* A continuous assignment such as `assign dst = src;` copies fixed
  unpacked arrays in declaration order. With `logic src[1:0]; wire dst[0:1];`,
  `src[1]` drives `dst[0]`. Use equal extents and equivalent
  integral element types, or supply a positional pattern such as
  `assign dst = '{a, b};`. Assign individual words for delay or strength.
  [Explicit net declarations](tests/sv_ports/arrays.rs) such as
  `wire integer count;` and `wire time stamp;` retain four-state values.
* [Integral nettypes](../rspice-core/src/xspice/verilog/tests/packages.rs)
  such as `nettype logic signed [7:0] sample_t;` take a single whole-net
  driver unless a resolution function is supplied. Four-state elements
  default to X. Two-state elements default to zero and convert X and Z
  bits to zero before resolution. Aliases share the original type. Ports
  of two user-defined nets must name the same type. Use a matching
  ordinary input or output for a one-way copy. Strengths and direct
  mixed-signal links for integral nettypes are unsupported.
* Use `nettype word_t bus_t with merge;` for multiple drivers. Declare
  `function automatic word_t merge(input word_t d[]);` in the module
  or a package. For example, a bitwise OR can use
  `merge = 0; foreach (d[i]) merge = merge | d[i];` before `endfunction`.
  The function runs even for zero drivers. Use `d.size()` to distinguish
  an empty array from an explicit zero. Flat integral types must match
  in state domain, signedness and fixed bounds. Keep the function free
  of side effects and independent of the design's state. Resolution has
  a per-call limit of 262,144 basic blocks plus 128 per driver, capped at
  16,777,216. Exceeding it ends the run with an error.
* A fixed unpacked record may contain `real` and fixed integral fields.
  For example, declare `typedef struct { real v; bit valid; } sample_t;`,
  then `nettype sample_t link_t;`. Drive `link_t n;` with a whole value,
  such as `assign n = '{1.2, 1'b1};`, and read `n.v` or `n.valid`.
  Positional and named assignment patterns, copies of the same declared
  type, and resolution functions on `sample_t d[]` are supported. Define
  the record once and reuse it. Another declaration with the same fields
  is a different type. Nested records, array fields, packed real fields
  and partial net drivers are unsupported.
  In a mixed transient, use `.esave x1.n.v` for one field or `.esave x1.n`
  for all fields. Each real member gives one numeric trace. Integral fields
  retain their declared bounds and signedness. All members refer back to
  the same declaration and drivers.
* The [Thevenin example](../rspice-core/tests/veriloga/fixtures/thevenin.sv)
  combines active branches using conductance in siemens. Positive injected
  current in amperes flows into the node. Each active branch needs finite
  values and positive resistance in ohms. An inactive branch is open.
  Unknown enables, flagged inputs and invalid active branches set
  `invalid` and clear `active`. A floating result has both flags clear.
  The voltage in volts is meaningful only when active. Use an explicit
  [sampled bridge](../rspice-core/tests/veriloga/authored_connect_modules.rs)
  to drive a loaded electrical node. The resolver alone cannot account
  for a continuous load, feedback or stored charge.
* An omitted ANSI input with a constant default gets its value after
  parameter specialization. An explicit `.name()` leaves it disconnected.
  A matching declaration in `.*` takes precedence over the default.
* [Clocked assertions](../rspice-core/src/xspice/verilog/tests/properties.rs)
  check one rising or falling edge at module scope. For example,
  `grant: assert property (@(posedge clk) disable iff (rst) req |-> ##[1:3] ack);`
  checks each request independently. A grant one to three clocks later
  satisfies it. Use `|=>` to start a cycle later. The total delay and the
  history depth of `$past` are each limited to 4,096 clocks. Use single-bit
  signals with `$past`, `$rose`, `$fell` and `$stable`. Use sized one-bit
  constants for bitwise operations and signed comparisons.
  The condition samples values before updates. The reset reads live values
  and cancels pending attempts even between edges. Repeated triggers of the
  same assertion in one physical time slot are refused. A failure reports
  the instance, source, tick and sampled values. An unfinished attempt at
  shutdown produces an informational message. An explicit `else` can call
  `$error("message")`, set a single-bit variable to 0 or 1 with a blocking
  assignment, or suppress the report with an empty statement. Multiple
  clocks in one property and unbounded sequences are unsupported.
* Use [`bind`](../rspice-core/src/xspice/verilog/tests/bind.rs) to
  attach a leaf assertion module without editing the design. For example,
  `bind lane: top.a, top.b check_word #(.W(WIDTH)) audit(.clk, .data(payload));`
  reads each selected lane's own `WIDTH`. Omit the colon and list to check
  all lanes.
  A direct instance path such as `bind top.bank[1].u probe p(.*);` is also
  supported. Write directives at compilation-unit scope or in the selected
  top module. Connect all inputs by simple name, position or `.*`. The
  checker can use local continuous logic and clocked properties. Arbitrary
  processes, output ports, nested attachments and the `checker` declaration
  syntax are unsupported.
* [Deferred immediate checks](../rspice-core/src/xspice/verilog/tests/assertions.rs)
  such as `assert final (valid) else $warning("invalid");` capture the
  decision when evaluated. A process that wakes again can discard a pending
  report. `#0` reports mature in the observed region, before reactive
  assertion writes. `final` reports wait until the postponed region.
  Use `assert` or `assume` with a default diagnostic or a plain string
  passed to `$info`, `$warning` or `$error`.
* [Static interfaces](tests/sv_ports/interfaces.rs) can have value and
  packed type parameters. Connect a concrete instance to `channel p`,
  `channel.sink p` or a generic `interface p`. A modport exposes its listed
  signals. Inputs are read-only, and inouts require nets. Views propagate
  through wrappers. Probe the concrete instance member, such as `bus.data`.
  Use an ordinary module with scalar or vector terminals for a schematic
  boundary. Virtual interfaces and clocking blocks in interfaces are unsupported.
* Use [named clocking blocks](../rspice-core/src/xspice/verilog/tests/clocking.rs)
  at module scope to sample scalar or packed integral inputs. Vector samples
  retain the declared bit order and signedness. Declare the block before use.
  For example, `clocking cb @(posedge clk); input d; input #0 now=d; endclocking`
  captures `cb.d` just before the time slot (`#1step`) and `cb.now` after
  blocking and nonblocking assignments settle (`#0`). Wait for `@(cb)` to read
  both samples. A reactive assertion write leaves the stored values intact.
  Use one rising or falling edge per block. Repeated triggers of one block
  in a single physical time slot are refused.
* A clocking output drives a whole scalar or packed integral variable.
  For example, `clocking cb @(posedge clk); input d; output #2ns q; endclocking`
  with `always @(cb) cb.q <= cb.d;` drives the sampled data 2 ns after the edge.
  Skew defaults to zero and can be a constant delay or a parameter. Set both
  defaults with `default input #1step output #0;`. A drive between clock events
  captures its right-hand side immediately and waits for the next edge.
  Zero-skew writes run after sampling and before `$strobe`. Only the last write
  to an output in the same Re-NBA pass takes effect. Read `q` to see the driven
  value. Each write-only clocking output needs a distinct variable.
  Other input skews, net outputs, partial drives, inouts and cycle delays
  are unsupported.
* Task arguments, function arguments, function results and named block
  locals can also use `logic`. In a SystemVerilog routine port list,
  `function logic [7:0] pair(logic [3:0] a, b);` declares two four-bit
  inputs. A new direction starts a new type declaration.
* In SystemVerilog procedural `for` loops, any of the initialization,
  condition and update may be empty. A missing condition is always true.
  A loop such as `for (;;)` still needs to yield or terminate.
* [Structural digital ports](../rspice-core/src/xspice/verilog/tests.rs)
  accept non-ANSI header aliases, repeated names, constant selections and
  same-direction concatenations. Leave empty slots unconnected. Use ordinary
  named ports for real nets and discipline boundaries.
* A `defparam` can select indexed instances, generated scopes and parameters
  in named blocks and routines. For [deep targets](src/semantic/defparam.rs)
  through multiply instantiated parents, pass the parameter down explicitly.
* Plain Verilog mode accepts the Icarus extension of two packed dimensions
  on module-level nets and regs, up to 131,072 bits total. The rightmost
  dimension varies fastest. A row index may be dynamic. Use constant
  columns within a row. Flatten higher ranks, ports and declarations that
  combine this form with unpacked dimensions.
* [Driver delays](../rspice-core/src/xspice/verilog/tests/delays.rs)
  can sample a changing delay when the input changes, including on a
  real net. [Automatic tasks](tests/digital_process_execution.rs) keep
  their own arrays across suspended processes. A nonblocking assignment
  cannot defer an event control that references an automatic variable.

In discrete expressions `'0`, `'1`, `'x` and `'z` fill the context width.
For example, `reg [7:0] mask;` followed by `mask='1;` sets eight bits.
In a concatenation each literal occupies one bit. An explicitly sized
literal still needs a base, as in `4'bxxxx`. A module-level
`integer unsigned` is a four-state 32-bit unsigned variable.

In a `specify` timing check such as `$setup(d,posedge clk,1,n)`, declare
the notifier `n` as a variable, for example `reg n;`. A wire fails
[declaration checking](tests/digital_grammar.rs) even when timing check
execution is disabled. This follows IEEE 1364-2005 A.7.5.2 and differs
from the Icarus `timing_check_syntax` and `timing_check_delayed_signals`
fixtures.

### Analog output and control

These results apply to runtime-compiled modules in a deck. The
[CLI](../rspice-cli/tests/veriloga_diagnostics.rs) and
[workbench](../rspice-app-runs/src/simulation/controller/tests/run_checks.rs)
run the same [task probe](../../tests/verilog/ams/examples/task_probe.va)
at the operating point and at 1 ns in a 3 ns transient. Change `operation` in
[console.cir](../../tests/verilog/ams/examples/console.cir) to try each case.

| Operation | Accepted call | CLI exit | Transient result and workbench evidence |
| ---: | :--- | ---: | :--- |
| 0 | `$display("param=%s", text)` | 0 | Runs to 3 ns. The console prints `param=actual-text` once. |
| 1 | `$stop` | 0 | Ends at 1 ns with an informational stop reason. |
| 2 | `$error` | 3 | Records a failed check and continues to 3 ns. |
| 3 | `$fatal` | 3 | Records a failed check and ends at 1 ns. |

All four cases retain the last accepted sample. Diagnostics identify the
instance, file and line. `$display` and `$strobe` end their line. `$write`
leaves it open. These tasks publish only accepted points. `$debug` also
reports rejected evaluations.

An `@(initial_step) $monitor(...)` registration stays active across accepted
points. A later registration replaces it. Bare `$abstime` and `$realtime`
print when another argument changes. A compound expression such as
`2.0 * $abstime` can itself trigger output. `$monitoroff` pauses reporting,
`$monitoron` resumes it and `$fclose` cancels the corresponding file monitor.
See [accepted-point, retry and restart tests](../rspice-core/tests/veriloga_system_tasks.rs).

The [preprocessor](src/preprocessor.rs) reports unknown macros and
directives. `` `begin_keywords `` and `` `end_keywords `` select and restore
the [keyword set](tests/sv_grammar.rs). `` `unconnected_drive pull0 `` or
`` `unconnected_drive pull1 `` sets the pull for
[unconnected inputs](../rspice-core/src/xspice/verilog/tests/values.rs)
until `` `nounconnected_drive `` or `` `resetall ``. Cell markers, `` `line ``
and ignored pragmas produce `VA-PARSE-IGNORED-DIRECTIVE` warnings.

Real `%` is a remainder, differentiated as `da - trunc(a/b)*db` away from its
discontinuities. Analog real-to-integer assignment rounds to nearest, half away
from zero; that conversion and the integer bitwise and shift rules live in
`rspice-veriloga-runtime`, so every backend shares them.

## Feature flags

| Flag | Effect |
| :--- | :--- |
| `rust-codegen` | On by default. Offline Rust-source emitter and the `rspice-veriloga-gen` binary. Disable default features for runtime-only compilation; the serialized artifact types in `generated_source` stay available |
| `native` | RSpice-owned native JIT. Requested native mode is full native JIT or typed construction error, with no bytecode fallback. Pulls in the Windows APIs for executable memory (`windows-sys`) |
| `wasm-jit` | Browser JIT backend, adding `wasm-encoder` and `wasmparser`. Reached through `rspice-core/veriloga-wasm-jit` |
| `native-bytecode-contract-tests` | Internal. Implies `native` and exposes `compile_native`, which JITs straight from the bytecode model without a canonical artifact. Backend contract tests only: production native users supply canonical IR and must not enable it |

`rspice-core` disables this crate's defaults, because simulation does not need
Rust-source emission, and maps the rest as `veriloga` (interpreter),
`veriloga-native` and `veriloga-wasm-jit`, adding a blake3-keyed on-disk cache
for compiled models. Its `veriloga-builtins` feature is a different path
entirely: it selects pre-generated artifacts and does not link this compiler.

Backend qualification is report-only by default, so an editor can show every
target's readiness. Release tooling that must not fall back to the interpreter
sets `interpreter_fallback: InterpreterFallbackPolicy::Reject` on the
requested backends; an unavailable or refusing backend then
returns a typed `BackendQualification` error instead of running bytecode.

A signed macOS executable that enables the hardened runtime must be signed
with [`RSpice.entitlements`](../rspice-app/macos/RSpice.entitlements), which
grants only Apple's narrow `MAP_JIT` and JIT write-callback permissions.

## Generating the built-in device models

`rspice-veriloga-gen` walks a tree of Verilog-A sources, compiles each module
to canonical IR, and emits one Cargo package per model into
`crates/rspice-veriloga-models/models/` alongside the catalog's `registry.rs`,
`README.md` and `manifest.txt`. The catalog README is generated too: its model
table comes from the same package list as the catalog's features, and the
manifest authenticates it like every other file there.

```bash
# Full regeneration; rewrites every device, registry.rs, README.md and manifest.txt
cargo run -p rspice-veriloga --profile generator --bin rspice-veriloga-gen -- \
    regenerate-builtins [--models PATH] [--out PATH] [--jobs N]

# One model at a time while iterating; writes to target/veriloga-generated-subset
cargo run -p rspice-veriloga --profile generator --bin rspice-veriloga-gen -- \
    generate-builtins-subset --filter FILTER [--models PATH] [--out PATH] [--jobs N]

# Verify the checked-in output is current; no writes
cargo run -p rspice-veriloga --bin rspice-veriloga-gen -- \
    check-builtins [--models PATH] [--out PATH]
```

`--models` defaults to `models/veriloga`. `--jobs` defaults to the available
parallelism capped at 4, or to `RSPICE_VERILOGA_GENERATOR_JOBS` when that is
set, and is clamped to the number of modules generated. `--filter` belongs to
the subset command alone: full regeneration rejects it, because a partial
rewrite would leave the registry and manifest describing devices that are no
longer there. The subset command rewrites none of `registry.rs`, `README.md`
or `manifest.txt`, so its output is for inspection, not for committing. The
`generator` profile is release-optimized; the full corpus under the dev profile
is impractically slow.

Staleness rests on two digests recorded in `manifest.txt`. The
`source_tree_digest` covers the model sources under `--models`; the
`generator_digest` covers the `GENERATOR_SOURCE_DIGEST_INPUTS` list in
`src/rust_backend/builtins.rs`, every compiler source a generator run compiles,
`build.rs`, `Cargo.toml` and the workspace `Cargo.toml`/`Cargo.lock`, so
editing the compiler invalidates its output exactly as editing a model does.
The in-process runtime backends are the deliberate omission, and the comment on
that list says why they cannot move a generated byte. `check-builtins` compares
both and fails with the exact regeneration command when either moved.

Two markers steer discovery: `.rspice-veriloga-skip` excludes a directory, and
`.rspice-veriloga-profile` supplies the `defines`/`undefines` a source needs to
preprocess. A profile also accepts `namespace SOURCE::MODULE=HEX_ID`, with
`SOURCE` relative to the profile directory and `HEX_ID` eight hexadecimal
digits, which preserves published generated paths and duplicate model names
across source repairs, one declaration per source and module. Discovery rejects
a missing source or module, and generation rejects a colliding folder or
package name before writing anything.

There is one emitter and no tier to select. A model either lowers through the
canonical CFG backend or generation fails naming the construct that stopped it.

## Testing

```bash
cargo test -p rspice-veriloga                      # interpreter paths
cargo test -p rspice-veriloga --features native    # + native JIT contract
cargo test -p rspice-veriloga --features native --test branch_matrix --test expression_semantics
cargo test -p rspice-core --features veriloga --test veriloga branch_sources
cargo test -p rspice-core --features veriloga --test veriloga language_forms
```

Most suites under `tests/` require `rust-codegen`, which is on by default; the
per-suite `required-features` entries in `Cargo.toml` name them. Whole-corpus
gates are `#[ignore]`d, because they are qualification evidence rather than a
fast check. Run them explicitly when working on the compiler frontier or on
generated built-ins:

```bash
cargo test -p rspice-veriloga --test shipped_cmc_compile \
    shipped_veriloga_models_compile_end_to_end -- --ignored --nocapture
cargo test -p rspice-veriloga --test canonical_device \
    the_whole_corpus_reports_what_the_canonical_backend_carries -- --ignored --nocapture
```

The [BSIM4.8 compilation test](tests/bsim4_frontier.rs) looks for
`RSPICE_BSIM4_VA` first, then `models/veriloga/bsim4.va`. With neither
source available, the optional case returns without compiling a model.

One external BSIM4.8 file (SHA-256
`ee3d51a229d117b5f36af49b030b0053f9b8e89463459a836e7ee11e6d580ded`)
uses [unnamed noise branches](#switch-branches-and-loops) across ideal
drain and source shorts. This disconnects both internal terminals. The
[optional comparison](../rspice-core/tests/veriloga/device_engine_roundtrip.rs)
correctly fails for that source. At VGS = 0 V, VDS = 1.2 V and 27 °C the
external file gives zero drain current and the native device gives
182.638 pA. If your license permits editing a local copy, give each
parallel noise contribution its own named branch. That control gives
173.921 pA with its default nominal temperature. The original and the
control are separate inputs. RSpice does not rewrite either file.

[The audit script](../../tools/ci/veriloga_audit.py) checks the inventory by
default. Pass `--sar PATH_TO_RSPICE` to run the full ADC deck and check all
32 codes, conversion times and VCD signals. `--replay FILE` checks a saved
report. With fresh December 16 replay reports, pass
`--dec16 CLI.tsv VM.tsv NATIVE.tsv` to check all 30 CLI values and
nine matrix results per backend. Record skipped checks and expected refusals separately from
simulations whose outputs were compared.

Licensed under the [RSpice License](../../LICENSE).
