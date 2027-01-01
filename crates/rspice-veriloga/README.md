# rspice-veriloga

RSpice compiles Verilog-A device models, mixed-signal Verilog-AMS modules
and digital Verilog and SystemVerilog designs. Use `.va` or `.vams` for
Verilog-AMS and `.sv` for SystemVerilog. The compiler accepts a subset
of each language.

[Check a model](#check-a-model) · [Capability matrix](#capability-matrix) ·
[Language support](#language-support) · [Digital timing](#digital-declarations-and-timing) ·
[Rust API](#entry-points) · [Testing](#testing)

## Check a model

With [`rspice` on your PATH](../rspice-cli/README.md), save
this resistor as `resistor.va`.

```verilog
`include "disciplines.vams"
module resistor(p, n);
  inout p, n;
  electrical p, n;
  parameter real r = 1000.0 from (0:inf);
  analog I(p, n) <+ V(p, n) / r;
endmodule
```

Save `divider.cir` in the same directory. The `X1` instance overrides
the default resistance with 2 kΩ.

```spice
* Voltage divider
.va "resistor.va" module=resistor
V1 in 0 3
R1 in out 1k
X1 out 0 resistor r=2k
.op
.end
```

```bash
rspice compile-va resistor.va --show-usage
rspice check divider.cir
rspice run divider.cir
```

`compile-va` prints the interface and example netlist cards. `check`
validates the connected circuit. The simulation should report these values.

```console
DC Operating Point:
  V(IN) = 3.000000000e0 V
  V(OUT) = 2.000000000e0 V
  I(V1) = -1.000000000e-3 A
```

Use `--module NAME` for a file with several modules. Add `--backend native`
to `compile-va` to require native code generation with the default parameters.
Run the actual circuit to check parameter overrides and analysis support.

## Capability matrix

| Language or feature | Scope | Examples and checks |
| --- | --- | --- |
| Verilog-A and Verilog-AMS | Verilog-AMS 2.4 subset with selected 2023 math and event features | [Analog operators](#language-support) and [mixed events](#mixed-event-controls) |
| Digital Verilog | IEEE 1364-2005 subset with four-state values, delays, timing checks and SDF annotation | [Standalone testbench](../rspice-cli/README.md#standalone-verilog-hdl-run) |
| SystemVerilog | IEEE 1800-2017 subset with packages, packed types, RTL processes, real nettypes and clocked properties | [Declarations](#digital-declarations-and-timing) and [assertions](#assertions) |
| Mixed signals | Connect modules at discipline boundaries, discrete real nets and electrical interfaces | [Bus example](../../README.md#verilog-ams) and [resolution rules](#discipline-resolution) |

| Analysis | Behavior with HDL |
| --- | --- |
| Operating point | Settle the coupled circuit at time zero. |
| DC sweep | Carry [digital state](../rspice-core/tests/veriloga/mixed_dc_sweep_state.rs) between points unless `RESTART=YES`. |
| Transient | Advance the analog circuit and digital events together, with [retry and restart](../rspice-core/tests/veriloga/mixed_resume.rs). |
| AC | Linearize at the [held digital equilibrium](../rspice-core/tests/veriloga/mixed_small_signal_held.rs). |
| Noise | Include analog noise with converter levels held fixed. |
| Transfer function | Measure DC gain with the digital state held fixed. |
| Sensitivity | Perturb the analog circuit around the same digital state. |
| Pole-zero | Continuous rational dynamics run directly. Sampled filters and transport delays need [separate studies](#pole-zero-studies). |
| Periodic steady state | Driven [mixed shooting](#mixed-periodic-solves) checks the analog orbit and linked digital state. |
| Harmonic balance | A single tone can use an independent periodic digital drive. Live analog feedback into the digital schedule requires coupled simulation. |
| Envelope | [Slow-time integration](#runtime-harmonics-and-envelopes) excludes live digital state and explicit `$abstime`. |
| Quasi-periodic | Operators run at signed tone combinations. Live digital state and explicit `$abstime` are unsupported. |

The [engine](../rspice-core/src/engine/analysis_capability.rs) checks each
instance against the requested analysis. See the
[release notes](RELEASE_NOTES.md) for migration examples.

### Building a component

For HDL includes the compiler searches beside the including file, then
in `-I` directories, configured `paths.veriloga_includes` and the
[built-in headers](src/stdlib.rs). A virtual project uses its sealed
source bundle and built-in headers. On `compile-va`, `-D` defines a
preprocessor macro. On `run` and `check`, it sets a SPICE parameter.

In [Import Verilog-A/AMS](../rspice-app-code/src/workbench/documents/source_editing/veriloga/import.rs),
select the folder containing the model and headers. In the browser,
use **Locate** for missing files. Set include paths and macros before
**Read modules**, review dependencies, then choose **Create cells**.
Change the entry module or macros in [Build settings](../rspice-app-code/src/workbench/app/dialogs/veriloga_build_settings.rs).

Expose each schematic port once. Buses expand to one node per member,
starting at the left index. Check the [symbol](../rspice-app/src/feature_tests/code/veriloga_interface.rs)
after changing a port. Use **Update symbol** if its pins have drifted.
The editor reserves [`m` for multiplicity](../rspice-design/src/library/metadata.rs).

### Discipline resolution

Use `` `default_discipline low wire `` to set a declared discipline named
`low` for `wire` nets. A [qualified default](tests/lrm_operators.rs)
applies to that declared type only, even for aliases such as `tri` and
`wire`. A bare `` `default_discipline `` clears the defaults.

The default `basic` mode resolves structural wires from their children.
`.options discipline_resolution=detail` propagates continuous domains down
the hierarchy before converter selection. To apply this to one source, use
`.va "top.vams" module=top discipline_resolution=detail`. For an interface
check, use `compile-va --discipline-resolution detail`.

Set `vsup` in a connect rule or give the default converters a supply with
`.param vcc=1.8` as in [rotate.cir](../../tests/verilog/ams/examples/rotate.cir).
Otherwise the builder looks for a rail through the passive network at
each boundary. It [reports a 3.3 V fallback](../rspice-core/tests/veriloga/boundary_supply_derivation.rs)
if there is no rail and rejects ambiguous rails. Built-in `a2d` switches
at half the supply. For strong logic levels `d2a` drives ground or the
supply through 20 Ω. Use `rspice check DECK --converters` to see the
inserted converters.

## Language support

Use a digit on both sides of a decimal point, for example `0.5` and `12.0`.
Both ANSI and non-ANSI ports are supported. Models can declare internal
nodes, named branches, ground nets, disciplines and derived natures.
A ground declaration inherits the declared discipline or defaults to
electrical.

| Construct | Supported forms and limits |
| --- | --- |
| Parameters | Dependent defaults, `localparam`, `aliasparam`, string sets, [bounds and exclusions](../rspice-cli/tests/compile_va.rs) and `paramset` |
| Variables | [Multidimensional arrays](tests/array_vars.rs), fixed and runtime indices, array initializers and overrides |
| Control flow | `if`, `case`, `for`, `while`, `repeat` and elaboration-time `genvar` loops |
| Integration | `ddt`, `idt`, `idtmod` and derivatives with `ddx` |
| Waveforms | `absdelay`, `transition`, `slew` and `last_crossing` |
| Filters | `laplace_nd`, `laplace_np`, `laplace_zd`, `laplace_zp` and the corresponding `zi_*` forms |
| Events | `initial_step`, `final_step`, `cross`, `above`, `timer` and [digital changes](#mixed-event-controls) |
| Queries | `$temperature`, `$vt`, `$thermal_vt`, `$abstime`, `$realtime`, `$simparam`, [`$simparam$str`](tests/analysis_queries.rs), `$param_given`, `$port_connected`, `$mfactor` and `analysis()` |
| Probes | [`$simprobe("r1", "i")`](../rspice-core/tests/veriloga/veriloga_simprobe.rs) reads another instance's reported quantity. An optional third argument supplies a fallback. |
| Simulation controls | `$bound_step`, `$discontinuity` and [output and termination tasks](#analog-output-and-control) |

### Switch branches and loops

A source branch with no executed contribution is open for that evaluation.
Contributions of the same kind add. Switching between voltage and current
replaces the previous total. Reversing the terminal order changes the
reference sign on the same unnamed branch. Try the [ideal relay](../rspice-cli/README.md#checking-an-ideal-relay).

To put a noise source across an ideal short, use a **separate named branch**.

```verilog
branch (di, d) rd_noise;
analog begin
  V(d, di) <+ 0;
  I(rd_noise) <+ white_noise(power, "Rd");
end
```

Writing `I(di,d)` instead replaces the short with a current source. In DC
and AC, `white_noise` returns zero, leaving that branch open. See the
[branch tests](../rspice-core/tests/veriloga/branch_sources.rs) and
[Verilog-AMS 2023, sections 4.6.4, 5.4.1 and 5.6.1.3](https://accellera.org/images/downloads/standards/v-ams/VAMS-LRM-2023.pdf).

Each contribution in a runtime loop needs a fixed target. Use either
potential or flow contributions for a given branch in that loop. Use
`genvar` to select different branches or unroll analog operators. A runtime
loop cannot feed a `ddx` result back into its operand.

### Derivatives and switched gains

`k * ddt(q)` applies the current gain to the derivative. If `q` is constant,
the result is zero even when `k` changes. Write `ddt(k * q)` to differentiate
the full charge.

Compact models that switch fixed weights outside `ddt` can opt into
terminal charge routing with `(* rspice_terminal_charges *)` before the
top-level module or `CompilerOptions::terminal_charges`. The generator
enables this convention for built-ins. Routing requires recoverable
first-order charges.

An `idt` assertion holds the output at the initial condition. Integration
resumes from the last point at which the assertion held. Align changes with
`cross` or `timer` to place them at the event time.

### Analog functions and conversions

The compiler inlines analog functions, including `output` and `inout`
arguments. Each call to the [relay function](../rspice-cli/README.md#checking-an-ideal-relay)
has its own local array. [Array tests](tests/array_vars.rs) cover dynamic
indices and derivative propagation.

- Use `expm1` and `ln1p` for small arguments. Their dollar-prefixed forms
  also work. For a power of two use `pow(2.0, x)`.
- Real-to-integer assignment rounds to the nearest integer, with half ties
  away from zero. `$rtoi` truncates toward zero. Verilog-AMS `integer`
  arithmetic wraps at 32 bits.
- A conditional expression uses the common type of both branches.
  `(1 ? 3 : 3.0) / 2` gives 1.5. Parameter initialization skips inactive
  operands of `?:`, `&&` and `||`.
- `$limit` accepts a user function or a supported selector such as
  `"pnjlim"`, `"fetlim"`, `"limvds"`, `"limitlog"` or `"pnjlim_new"`.
  The one-argument form applies the per-iteration step limiter.

**Exponential limiting.** New external sources, `compile-va` and
`CompilerOptions::for_external_source()` use [strict `limexp`](tests/limexp_strict.rs).
The solver limits Newton updates until it can accept the true exponential
and slope. Run each strict call on every Newton iteration. Use `exp` in
parameter defaults and bounds.

To replay an older deck, use `.options limexp=legacy` and
`compile-va --limexp legacy`. Legacy mode uses the tangent to `exp`
above 80. `CompilerOptions::default()` and the shipped generated models
use legacy behavior. Recompile a saved model before changing its mode.

### Tables, filters and noise

[`$table_model(x, y, "data.tbl", "1C,3L;2")`](tests/table_multidimensional.rs)
interpolates output column 2. Inputs go from the outermost to the innermost
dimension. Use whitespace or commas between numbers and one row per line.
A file path resolves relative to the source containing the call.

| Table option | Meaning |
| --- | --- |
| `1`, `2`, `3`, `D` | Linear (default), quadratic spline, cubic spline or nearest value |
| `C`, `L`, `E` | Clamp, extend linearly (default) or fail outside the range |
| `I` | Skip a data column |

Laplace coefficients and roots can use literals, parameters and expressions
derived solely from parameters. The compiler specializes these values per
instance. A sampled `zi_*` filter's period also becomes fixed when instance
parameters resolve. Both `{...}` and `'{...}` work for filter vectors.

`white_noise`, `flicker_noise`, `noise_table` and `noise_table_log` provide
noise sources. Reusing one process through an expression preserves
correlation and cancellation. Separate processes are uncorrelated. For
[noise tables](tests/noise_spectra.rs), supply unique frequencies in Hz
and power densities. Both columns must be finite and nonnegative, or
strictly positive for logarithmic interpolation. Outside the tabulated
range the nearest endpoint applies.

`ac_stim("ac", mag, phase)` excites an AC sweep. Magnitude defaults to 1
and phase to 0 radians. The stimulus is zero in large-signal analyses and
does not drive noise analysis.

### Solver tolerances

The [engine defaults](../rspice-core-base/src/constants.rs) are
`RELTOL=1e-3`, `VNTOL=1e-6` V, current tolerance `1e-12` A and
`CHGTOL=1e-14` C. A discipline can declare `potential.abstol` and
`flow.abstol` separately. When ports share a physical node, the
[engine combines the strictest explicit limits](../rspice-core/tests/veriloga/nature_tolerances.rs)
for potential and flow independently.

| Operator | Tolerance behavior |
| --- | --- |
| `transition` | Optional fifth argument in seconds. Zero requests exact placement of a revealed corner. Omitting it keeps the default step controls. [Corner tests](tests/transition_tolerance.rs) |
| `laplace_*` | Fourth argument in output units. A positive constant or nature such as `Voltage` controls the dynamic part of the filter. A pure gain adds no integration error. [Low-pass tests](../rspice-core/tests/veriloga/language_forms.rs) |
| `timer` | An explicit zero tolerance preserves the requested deadline subject to representable time resolution. Preserve empty argument positions when supplying an enable. [Timer tests](tests/timer_semantics.rs) |

Event tolerances must be finite and nonnegative. The module attribute
`(* rspice_vams_2023_event_tolerances *)` enables
[live tolerance expressions](tests/event_semantics.rs) with runtime checks.

## Mixed and digital models

### Mixed event controls

In an analog block, `@(posedge clk[0])` samples a rising bit.
`@(data[pick])` reacts to changes in the selected value, including a change
caused by a new index. Use `@(r)` for a discrete real change. Only integral
values can have edge qualifiers. Use a timer for periodic sampling.

[Computed event expressions](../rspice-core/tests/veriloga/analog_change_events.rs)
track the signals read by their functions. Use pure automatic functions
with input arguments and acyclic control flow. Compute stateful results
in a digital process and observe its output.

A digital edge samples operands when the current Active queue settles.
A blocking write is visible then. A subsequent edge can see a nonblocking
update later in the same tick. A rejected step restores pending edges and
held outputs. An independent timer or crossing settles after the Active
callback. A control combining coincident triggers with `or` runs once.
See the [subscription tests](../rspice-core/tests/veriloga/analog_event_subscriptions.rs).

### Packed values at real conversions

A packed integer constant keeps its width before conversion to real.
For example, `2.5 + (8'd255 + 8'd2)` gives 3.5. In a continuous expression,
a live packed signal up to 31 bits reads as a zero-extended integer even
for a signed declaration. Wider signals use their declared signedness
and binary64 rounding. See the [packed arithmetic tests](tests/analog_control_flow.rs).

In SystemVerilog, `real'(3)/2` gives 1.5 and `real'(3/2)` gives 1.0.
Use `real` for storage. [Binary32 conversions](tests/sv_expression_typing/shortreal.rs)
support `$bitstoshortreal` and `$shortrealtobits`.

### Four-state case comparisons

In `===`, `!==` and exact `case`, the fills `'0`, `'1`, `'x` and `'z`
repeat across the comparison width. For example, `4'b1111 === '1` is
true and `4'b1111 === 1'b1` is false. The Verilog-AMS frontend accepts
these fills as an extension. Analog code can compare four-state storage
and constant bit or part selects. Numeric analog reads of X or Z fail.

### Four-state real nets

Plain `wreal` permits one driver by default. `wrealsum`, `wrealavg`,
`wrealmin` and `wrealmax` resolve numeric drivers. Use `wreal4state`
for [X and Z support](../rspice-core/src/xspice/verilog/tests/wreal4state.rs).
Use `` `wrealZState `` to release a driver or `` `wrealXState `` to drive
an unknown.

| Active drivers after ignoring Z | Resolved state |
| --- | --- |
| None | Z |
| One number or several equal numbers | The number |
| Different numbers or any X | X |

Multiple active drivers generate a warning even when they agree.
Electrical converters open for Z and diagnose X. For a real tag use
`==` or `!=`. `===` and `!==` require integral operands.

Keep the numeric trace and its `bus$state` companion together when
exporting `.esave` or `$dumpvars`. A value is valid only while the
companion is `1`. An X or Z may leave the last number visible. In VCD
the companion uses `0` for a numerical failure.

### Digital declarations and timing

Use [`rspice hdl run`](../rspice-cli/README.md#standalone-verilog-hdl-run)
for a standalone testbench. For `.v` sources that need SystemVerilog, add
`--systemverilog`. In Rust, [`HdlTestbenchOptions`](../rspice-core/src/xspice/verilog.rs)
provides `verilog_mode` for IEEE 1364-2005 keywords and `source_language`
for an explicit base language. Named `.sv` and `.svh` files select
SystemVerilog. Enable Icarus extensions separately with `icarus_extensions`.
`default_time_scale` supplies a fallback where HDL has no timing declaration
(default 1 ns/1 ns). `recursive_module_limit` bounds same-module ancestors.

| SystemVerilog feature | Rules to keep in mind |
| --- | --- |
| Ports | `input logic` and `inout logic` declare nets. `output logic` declares a variable. Use `wire logic` for resolved drivers. An omitted input can use a constant default. An explicit `.name()` leaves it disconnected. |
| [RTL processes](tests/sv_processes.rs) | `always_comb` and `always_latch` run once at time zero. `always_ff` takes one event control. Give each written bit a single procedural owner. |
| [Packed types](tests/sv_ports/type_parameters.rs) | Typedefs and type parameters can carry multiple dimensions. A signed element can sign-extend while a part select zero-extends. |
| [Array queries](tests/sv_expression_typing/queries.rs) | `$bits` and `$dimensions` inspect the type without evaluating an index expression. Fixed unpacked array copies follow declaration order. |
| [Records](tests/sv_expression_typing/records.rs) | Packed structs support nested fields. Packed union views require equal widths. Package routines bind casts and field layouts in the declaring package. |
| [Void functions](tests/sv_expression_typing/arguments.rs) | Call `function void` as a statement. It runs synchronously and copies outputs back even on `return;`. Delays, waits, task calls and return values are invalid. |
| [Interfaces](tests/sv_ports/interfaces.rs) | Select array elements with constant indices or a `genvar`. Modport inputs are read-only and inouts require nets. Use scalar or vector module pins at schematic boundaries. |
| [Clocking blocks](../rspice-core/src/xspice/verilog/tests/clocking.rs) | In modules and interfaces, `#1step` samples before the slot and `#0` after blocking and nonblocking updates. A `modport agent(clocking cb)` exposes the event and its signals. Drive whole outputs with `<=`, as in `always @(b.cb) b.cb.result <= b.cb.current;` |

For [user-defined nettypes](../rspice-core/src/xspice/verilog/tests/packages.rs),
declare the type once and reuse it at each port. Multiple drivers need a
resolution function. Keep it independent of design state and handle an
empty driver array. For a real-valued SystemVerilog net, use a real
nettype. Built-in net types with real data are rejected.

The [Thevenin example](../rspice-core/tests/veriloga/fixtures/thevenin.sv)
combines branches by conductance. Its resolver has no continuous load
or charge history. Use an [explicit bridge](../rspice-core/tests/veriloga/authored_connect_modules.rs)
to drive an electrical node.

### Assertions

[Immediate checks](../rspice-core/src/xspice/verilog/tests/assertions.rs)
run when control reaches `assert`, `assume` or `cover`. A failed assertion
or assumption reports an error by default. Assumptions check the simulated
values without constraining them.

For a clocked check use `assert property` or `assume property`. This
example allows one to three rising edges for a grant.

```systemverilog
grant: assert property (@(posedge clk) disable iff (rst) req |-> ##[1:3] ack);
```

Each request starts an independent attempt. `|=>` starts the consequent
one cycle later than `|->`. The [property tests](../rspice-core/src/xspice/verilog/tests/properties.rs)
cover chained implications, bounded final repetitions such as `ack[*2:3]`,
generate scopes and overlapping attempts.

- Predicates sample values before updates. `disable iff` reads live values
  and can cancel pending attempts between edges.
- `$past` retains sampled packed words. `$rose` and `$fell` examine the
  least significant bit. History advances even when the property is disabled.
- Use one clock per property and bounded delays. Multiple triggers of one
  property in a single time slot and unbounded repetitions are unsupported.
- `hdl run --summary FILE` includes per-instance `properties` when present.
  Immediate checks have no clock or edge. Clocked properties track pending
  and canceled attempts. Use [`bind`](../rspice-core/src/xspice/verilog/tests/bind.rs)
  to attach a leaf assertion module without editing the design.

### Digital delays

[Driver delays](../rspice-core/src/xspice/verilog/tests/delays.rs) can
sample a changing delay when an input changes. Use one delay on a real
driver. Select a `min:typ:max` corner with `--hdl-delay-select`. The default
is `typ`. For mixed `run`, `--hdl-event-rounding floor` rounds XSPICE events
down to an HDL tick. The default rounds to the nearest tick.

In `specify` blocks, declare timing check notifiers as variables even
when checks are disabled. Use `--hdl-path-delays` and `--hdl-timing-checks`
to control path delays and checks independently.

### SDF annotation

`initial $sdf_annotate("cell.sdf", u1, , "binding.log", "MAXIMUM");`
applies timing data to `u1`. Relative paths use the HDL run directory.
Use literal filenames for prepared projects and browser workers.

The [SDF reader](../rspice-core/src/xspice/verilog/host/sdf/reader.rs)
accepts a subset of SDF 2.1, 3.0 and 4.0. Use `ABSOLUTE` or `INCREMENT`
with `IOPATH`, `PORT` and `INTERCONNECT`. `TIMINGCHECK` binds scalar
event pins to existing `specify` checks. Nested path conditions and SDF
timing-check conditions are unsupported. Later annotations leave previously
scheduled deliveries in place. See the [SDF tests](../rspice-core/src/xspice/verilog/tests/sdf.rs).

### Analog output and control

The [task probe](../../tests/verilog/ams/examples/task_probe.va) runs in
[console.cir](../../tests/verilog/ams/examples/console.cir). Change
`operation` to exercise each case.

| Operation | Call | CLI exit | Behavior |
| ---: | --- | ---: | --- |
| 0 | `$display` | 0 | Print `param=actual-text` once and run to 3 ns. |
| 1 | `$stop` | 0 | Stop at 1 ns. |
| 2 | `$error` | 3 | Record a failure and continue to 3 ns. |
| 3 | `$fatal` | 3 | Record a failure and stop at 1 ns. |

The [CLI](../rspice-cli/tests/veriloga_diagnostics.rs) and
[workbench](../rspice-app-runs/src/simulation/controller/tests/run_checks.rs)
retain the last accepted sample. `$display` and `$strobe` end their line.
`$write` leaves it open. `$debug` can also report rejected evaluations.

An `@(initial_step) $monitor(...)` registration stays active until
replaced. `$monitoroff` and `$monitoron` pause and resume it. Bare
`$abstime` and `$realtime` print when another argument changes. An
expression such as `2.0 * $abstime` can trigger output itself.
See [retry and restart tests](../rspice-core/tests/veriloga_system_tasks.rs).

## Analysis limits

### Pole-zero studies

Use `.PZ` for continuous rational dynamics. A stationary `idtmod` can
contribute locally if the phase is inside its wrap interval and the DC
integrand is zero. Use [`rspice pz-study`](../rspice-cli/README.md#verilog-a-pole-zero-studies-pz-study)
for sampled filters with a common clock or for a first-order Padé
approximation to a transport delay. The error bound applies to each delay
operator. Feedback can amplify that error.

### Runtime harmonics and envelopes

Harmonic balance accepts memoryless equations, charges, `ddt`, `idt` with
an initial condition, fixed `absdelay` and rational Laplace filters with
no pole at the origin. An integral input must have zero mean on the orbit.
Only single-period harmonic balance can sample a periodic `$abstime` expression.

[Envelope analysis](../rspice-core/tests/veriloga/veriloga_hb/envelope.rs)
advances charge, derivative and integral histories on a slow grid. A Laplace
filter can have at most one observable state. Use transient analysis for
sampled filters, wrapped integration, ramps and event detection. See the
[two-tone examples](../rspice-core/tests/veriloga/veriloga_hb/quasi_periodic.rs)
for quasi-periodic response.

### Mixed periodic solves

Set `.PSS` to the frequency of the **entire circuit's orbit**. A divide-by-two
output needs half the clock frequency. Use a whole number of HDL ticks.
[Event shooting](../rspice-core/tests/veriloga/mixed_periodic.rs) compares
digital state, suspended processes and pending updates across the boundary.
A pending one-shot can prevent closure even if the visible output repeats.

The shooting map carries histories for `idt`, `idtmod`, `laplace_*` and
`zi_*`. A sampled filter needs a whole number of samples per period.
Use transient analysis for delayed or ramped bridges, timing checks,
`absdelta`, `absdelay`, absolute time reads or external effects.

Single-tone harmonic balance can use an independent periodic digital
drive. Feedback into the digital schedule and changes in D/A conductance
require coupled simulation. Periodic small-signal and noise analysis of a
live scheduler remain unsupported. See the [refusal cases](../rspice-core/tests/veriloga/capability_refusals.rs).

## Compilation and execution

The compiler preprocesses and parses each source, checks names and types,
then lowers device equations and their derivatives to a shared canonical
representation. The [runtime](../rspice-veriloga-runtime/README.md) supplies
common arithmetic, event handling and accepted histories.

The current contracts are [canonical IR 311](src/canonical_ir/metadata.rs)
and [browser JIT ABI 28, emitter 101](src/wasm_jit/mod.rs).
After changing a contract, refresh this entry from the repository root
with `python tools/ci/veriloga_audit.py --update-versions`.

### Entry points

Start with `VerilogACompiler::new(CompilerOptions::for_external_source())`
for new input. Set `enable_ams` for mixed runtime reports. Choose a module
by name when the source declares more than one.

| API | Use |
| --- | --- |
| `compile`, `compile_module` | Produce bytecode for the interpreter. |
| `compile_runtime` | Compile bytecode and canonical IR from the same source and return a [runtime report](tests/runtime_compile_report.rs). |
| `compile_file_runtime_with_metadata_and_control` | Compile from disk and collect include dependencies. |
| `compile_virtual_runtime` | Compile a sealed [source bundle](src/virtual_source.rs) without host filesystem access. |
| `compile_canonical_ir`, `compile_canonical_ir_module` | Produce the canonical artifact for a backend. |
| `VerilogADevice::try_new` | Create a runtime instance with node bindings. Use `try_new_with_canonical_ir` for the native path. |

### Feature flags

| Backend | Feature and behavior |
| --- | --- |
| Bytecode | The interpreter remains available with `--no-default-features`. |
| Native JIT | `native` supports desktop x86-64 and ARM64 builds on Linux, macOS and Windows. Native execution requires successful construction. |
| Browser JIT | `wasm-jit` emits and validates a module per model. The [browser check](../../tools/ci/check_wasm_jit_browser.py) exercises the worker in Chromium. |
| Generated Rust | `rust-codegen` (default) enables the offline emitter and `rspice-veriloga-gen`. The generated catalog links against the runtime. |

To require a selected backend, use
`InterpreterFallbackPolicy::Reject` in its qualification options. Default
qualification reports readiness so an editor can show all available targets.
For hardened macOS builds see the [app entitlements](../rspice-app/macos/RSpice.entitlements).

The [Cargo manifest](Cargo.toml) also lists test features.
`native-bytecode-contract-tests` enables the [x86-64 parity suite](tests/route_parity.rs).
`digital-oracle`, `digital-oracle-a64`, `digital-oracle-wasm` and `frame-oracle`
compare compiled execution with the interpreter. `vm-census` counts interpreter
evaluations. Keep these features out of shipped builds.

### Reproducible math

The compiler and backends share binary64
[transcendental kernels](../rspice-veriloga-runtime/src/math.rs).
Reproducibility does not imply correctly rounded results for every input.
When changing a kernel, review the canonical numeric profile and browser
emitter version and regenerate the catalog.

### Embedding generated models

For defaults that depend on temperature, thermal voltage, multiplicity or
port connectivity, pass `ParameterContext` to
`Instance::try_new_with_parameter_context`. The ordinary constructor assumes
300.15 K, the runtime's default k/q, unit multiplicity and connected ports.
Refresh dependent defaults with `set_parameter_context`.

Schedule `next_filter_event_time` and preserve accepted history across
retries. For a known input step, pass its time to
`set_transition_input_step_origin` and check
`transition_corner_refinement_time` before accepting the step. See the
[filter host example](tests/canonical_device/filter_host.rs) and the
[control and file task contract](../rspice-veriloga-runtime/README.md#generated-control-and-file-tasks).

## Generating the built-in device models

From the repository root, check the
[generated catalog](../rspice-veriloga-models/README.md) without rewriting it.

```bash
cargo run -p rspice-veriloga --bin rspice-veriloga-gen -- check-builtins
```

To inspect a subset, use the subset command. It writes under
`target/veriloga-generated-subset` and leaves the catalog registry,
README and manifest alone.

```bash
cargo run -p rspice-veriloga --profile generator --bin rspice-veriloga-gen -- generate-builtins-subset --filter bsimcmg
```

For an intentional **full regeneration**, the following command rewrites
the model packages, registry, README and manifest.

```bash
cargo run -p rspice-veriloga --profile generator --bin rspice-veriloga-gen -- regenerate-builtins
```

- `--models` defaults to `models/veriloga`. `--out` selects the destination.
  For generation, `--jobs N` overrides `RSPICE_VERILOGA_GENERATOR_JOBS`.
  Automatic parallelism is capped at four workers.
- `.rspice-veriloga-skip` excludes a directory. `.rspice-veriloga-profile`
  supplies defines and undefines. A `namespace SOURCE::MODULE=HEX_ID` entry
  preserves a generated identity using a relative path and eight hex digits.
- `check-builtins` verifies the model sources, generated files and
  [generator inputs](src/rust_backend/builtins.rs). Changes to runtime
  sources or its Cargo manifest also require regeneration.

## Testing

Run these commands from the repository root.

```bash
cargo test -p rspice-veriloga
cargo test -p rspice-veriloga --features native --test branch_matrix --test expression_semantics
cargo test -p rspice-core --features veriloga --test veriloga branch_sources
cargo test -p rspice-core --features veriloga --test veriloga language_forms
python tools/ci/veriloga_audit.py
```

The [audit script](../../tools/ci/veriloga_audit.py) checks the inventory and
capability versions. Add `--sar PATH_TO_RSPICE` to simulate the ADC and check
all 32 codes, conversion times and VCD signals. Catalog comparisons live in
[the conformance suite](../../tools/rspice-conformance/README.md).

<details>
<summary>Whole-corpus and optional BSIM4.8 checks</summary>

```bash
cargo test -p rspice-veriloga --test shipped_cmc_compile shipped_veriloga_models_compile_end_to_end -- --ignored --nocapture
cargo test -p rspice-veriloga --test canonical_device the_whole_corpus_reports_what_the_canonical_backend_carries -- --ignored --nocapture
```

The [BSIM4.8 compilation test](tests/bsim4_frontier.rs) checks
`RSPICE_BSIM4_VA` and then `models/veriloga/bsim4.va`. Without either
source the optional case skips compilation.

One historical external BSIM4.8 source (SHA-256
`ee3d51a229d117b5f36af49b030b0053f9b8e89463459a836e7ee11e6d580ded`)
places [unnamed noise branches](#switch-branches-and-loops) across ideal
drain and source shorts. This disconnects both internal terminals.
The [optional comparison](../rspice-core/tests/veriloga/device_engine_roundtrip.rs)
fails for that file. At VGS = 0 V, VDS = 1.2 V and 27 °C it gave zero drain
current versus 182.638 pA for the native model. A separate control with
named parallel noise branches gave 173.921 pA at its default nominal
temperature.

</details>

[RSpice License](../../LICENSE)
