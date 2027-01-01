# rspice-simulation

RSpice uses this crate to prepare circuits, run analyses with
[rspice-core](../rspice-core) and retain results. The desktop app, the
[browser worker](../rspice-worker) and `rspice study` share these services.
The [simulation contract](../rspice-simulation-contract) defines the
editable plans and analysis settings.

## Choose an input

| Input | Entry point | Where the analyses come from |
| --- | --- | --- |
| Schematic | [`netlist_gen::generate_netlist_hierarchical_with_variables`](src/netlist_gen.rs) | The simulation plan supplies analysis lines and design variables. |
| Hand-written deck | [`manual_deck::build_manual_deck_queue_with_abort`](src/manual_deck.rs) | The deck's analysis cards determine the queue. |
| Circuit text and tasks | [`execution::prepare_headless_run`](src/execution/headless.rs) | The caller supplies a task graph. The circuit must omit analysis cards and `.control` blocks. |

For a schematic, check `NetlistResult.errors` before solving. Use `defects`
to identify specific problems and `line_map` to trace generated lines back
to the drawing. The hierarchy mapping and net geometry support cross-probing.

For a headless run, construct `HeadlessRunInput::new(source, origin, tasks)`.
The default resolver expects a self-contained circuit. Supply a sealed
source bundle for includes or use `HeadlessSourceResolver::Native` on a
native host. `preparation_limits` bound parsing and expansion.
`execution_limits` apply to the solver and result data.

## Prepare and dispatch a run

1. Retain the immutable `PreparedRunSnapshot` with
   [`PreparedRunAuthorization::retain`](src/execution/authorization.rs).
2. Call `consume(intent, verify)` immediately before dispatch. The callback
   checks that the inputs still match the retained snapshot. A failed
   check consumes the permit. Prepare the run again if the inputs changed.
3. Take the tasks with [`AuthorizedRunDispatch::into_tasks`](src/execution/snapshot.rs).
   For each task, pass completed prerequisite results to
   `resolve_dependency_artifacts` to obtain a `ResolvedTaskDispatch`.
4. Call [`SimulationRunner::start_prepared`](src/runner.rs) with that
   dispatch and a flag for live transient samples. Use `drain_transient_samples`
   for updates and `abort` for cooperative cancellation. Call `poll_result`
   until it returns `Some` before reusing the runner.
5. Convert a successful completion with
   [`result_conversion::convert(result, analysis_type, label, now)`](src/result_conversion.rs).
   The returned `AnalysisResult` belongs to [rspice-results](../rspice-results).

## Study document

[`StudyDocument::from_json(source, byte_limit, abort)`](src/study_document.rs)
rejects oversized input, unknown fields and unsupported versions. The host
still prepares and authorizes the run after parsing.

- Version 2 defines a circuit and named tasks with dependencies and numeric
  overrides.
- Version 3 also accepts one graph-wide `axis` (sweep, corner or Monte Carlo)
  and Verilog-A source bindings in `circuit.models`.

Resolve the circuit path relative to the study file. Include directories
and model sources are relative to the circuit. See the
[CLI study example](../rspice-cli/README.md#structured-studies-study)
for a complete input and commands.

## Schematic part tolerances

Choose **Mismatch** or **Both** in Monte Carlo setup to sample individual
resistor, capacitor and inductor tolerances. Windings specified by turns
on a core have no inductance tolerance to sample. **Process** varies shared
quantities and keeps individual tolerances nominal. A Gaussian tolerance
of 5% means three standard deviations. A uniform tolerance of 5% spans
95% to 105% of nominal.

Each placement has its own draw. For example, `XA/Xrc/R1` and `XB/Xrc/R1`
can share a process variable while their individual tolerances vary
independently. The netlister passes a separate multiplier down each
subcircuit path. SPICE `m` still controls electrical multiplicity.

The [generated `.TOLERANCE` cards](src/netlist_gen/passives.rs) use
`RSPICE_PART` and `RSPICE_SCALE` to identify placements and units. Older
executables may reject these fields. For literal values, trial records
report resistance, capacitance or inductance before multiplicity. For
nested expressions, a recorded multiplier of 1.025 means 2.5% above the
value resolved in that instance.

Verify's Contributors view fits measured outputs to the quantities that
varied at a given operating point. For `p` varying quantities, a joint fit
requires at least `p + 1 + max(p, 30)` complete trials. With fewer trials
or collinear inputs, it uses each quantity's squared correlation separately.
See the [contribution calculation](../rspice-results/src/monte_carlo_draws/contributions.rs)
for how to interpret the shares.

Rerun older studies if they held nested parts at nominal or omitted
part tolerances in Run Set trials. Opening a project preserves the
original recorded results.

## Feature flags

| Feature | Effect |
| --- | --- |
| `generated-veriloga-catalog` | Enable generated compact models in both schematic design and simulation. |
| `wasm-jit` | Enable the Verilog-A compiler's WebAssembly JIT. |
| `browser-worker` | Enable `wasm-jit` and the engine's WebAssembly JIT support for the worker. |
| `test-support` | Expose helpers to dependent test suites. |

## Testing

```bash
cargo test -p rspice-simulation
```

Native tests and builds with `test-support` accept these settings.

| Variable | Use |
| --- | --- |
| `RSPICE_TEST_TASK_THREADS` | Set a positive shared pool size independently of `--test-threads`. Restart the process to change it. |
| `RSPICE_TEST_DEFAULT_STACK=1` | Use the platform stack size on Windows debug builds. Leave `RUST_MIN_STACK` unset for comparison. |
| `RSPICE_TASK_TRACE` | Point to an existing directory to retain the last phases of unfinished tasks after a crash. |

[RSpice License](../../LICENSE)
