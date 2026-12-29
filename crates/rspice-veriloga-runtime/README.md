# rspice-veriloga-runtime

The runtime ABI of RSpice's generated Verilog-A models, and the shared rules
every Verilog-A backend executes. `rspice-veriloga`'s offline Rust backend
emits model code against this crate, each generated model crate under
`crates/rspice-veriloga-models/models/` depends on it and nothing else, and
the compiler's in-process backends (bytecode VM, native JIT, browser JIT) take
their integer, arithmetic, operator and phase rules from it, so all four
backends agree. It must not depend on `rspice-core`: the edges run
`rspice-core` to `rspice-veriloga-models` to each generated model to this
crate, and an edge back to the engine would close a cycle.

## What's in here

| Module | Contents |
| :--- | :--- |
| crate root | Model, terminal and parameter descriptors (`GeneratedVerilogAModelDescriptor`); parameter assignment with model-card or instance provenance, and declared-range validation; the evaluation context and the static and reactive stampers generated code writes through; noise descriptors and evaluation; persistent and checkpoint state; `limexp` and the limited exponentials; evaluation errors |
| `integration`, `integration_state` | `ddt`, `idt` and `idtmod` candidates over accepted history, and transactional `idtmod` state |
| `event_control` | `cross`, `above`, `timer` and `last_crossing` evaluation over accepted crossing history |
| `transport_delay` | Accepted `absdelay` history, shared with native devices in `rspice-core` |
| `absdelta` | Interpolated A/D observations for `absdelta` |
| `integer`, `array_index` | Verilog-AMS `integer` semantics (signed 32-bit wrapping, round-half-away conversion, logical shifts) and checked runtime array indexing |
| `arithmetic`, `polynomial` | Shared scalar arithmetic with extended-range intermediates; exact complex polynomial evaluation for bounded unit-circle responses |
| `analog_lifecycle`, `simparam` | Evaluation and analysis phases behind `analysis()`, and the `$simparam` set |
| `analog_effects` | The journal of analog system-task calls, published only when a step is accepted |
| `ground_reference` | Whether a module's contributions connect one of its ports to node 0 |
| `noise_frequency` | Frequency substitution for coherently routed noise tangents |

## Boundaries

- The compiler and the generator that writes code against this ABI:
  [`rspice-veriloga`](../rspice-veriloga/README.md), whose
  [Generating the built-in device models](../rspice-veriloga/README.md#generating-the-built-in-device-models)
  covers regenerating the catalog.
- The generated models and their feature-selectable catalog:
  [`rspice-veriloga-models`](../rspice-veriloga-models/README.md), whose
  README is generated with it.
- Routing a card or an `X` line to a generated model, and driving the
  instance in a circuit: [`rspice-core`](../rspice-core/README.md), through
  its `device::veriloga_builtins` adapter.
- The matrices the stampers write into: [`rspice-matrix`](../rspice-matrix).

## Entry points

The callers are generated code and the engine-side adapter in `rspice-core`.

- `GeneratedVerilogAModelDescriptor`: a model's identity and external
  contract: model and module names, source and checkpoint identities,
  terminals, parameters and internal nodes.
- `GeneratedParameterAssignment` and `GeneratedParameterOrigin`: a value with
  its model-card or instance provenance; a value written through the wrong
  storage class is rejected, because `$param_given` depends on it.
- `validate_generated_finite_parameter`, `validate_generated_parameter_bounds`
  and `validate_generated_parameter_bound_indices`: a declared parameter's
  finiteness, inclusive or exclusive bounds, and excluded values.
- `GeneratedEvalContext`, `GeneratedStamper` and `GeneratedReactiveStamper`:
  what one evaluation reads, and where its contributions go.
- `rspice_eval_ddt` and `rspice_eval_idt`: the analog operators over accepted
  history.
- `GeneratedVerilogAInstanceCheckpoint`: the per-instance state a transient
  checkpoint carries.

## Generated control and file tasks

A standalone generated model with `$stop`, `$fatal` or file output exposes
`dispatch_accepted_analog_tasks(instance, model, Some(&mut callback))`.
The [generated host tests](../rspice-veriloga/tests/canonical_device/tasks.rs)
compile and run these models against this crate.

1. For file I/O, install one [transactional file table](src/analog_files.rs)
   per instance with `set_analog_files` before initialization or restore.
   The host owns path policy, descriptor allocation and the backing store.
   Opening a file must stage creation or truncation until `accept`.
   Numerical probes work on a copy. Missing file support fails the evaluation.
2. Run initialization before taking speculative solver snapshots. Dispatch its
   accepted effects once. For subsequent points, evaluate with task recording
   enabled, validate every participating instance, apply acceptance and
   dispatch at the accepted boundary. A retry replaces candidate calls.
   The callback receives the original argument values in execution order.
   A missing callback returns an error and retains the accepted queue.
3. Format `$fdisplay`, `$fwrite`, `$fstrobe` and `$fmonitor` in the host.
   Call `event.files.deliver` with the first argument converted to a `u32`
   descriptor and the formatted text. Pass `None` for `$fclose`, and call
   `event.files.flush` for `$fflush`. Report any
   delivery errors and drain `take_analog_file_warnings` at the same boundary.
   `$debug`, `$fdebug`, `$fscanf`, `$fgets` and the other calls that read a
   file or a string remain outside this generated path.
4. Honor the returned `GeneratedTaskStatus`. Its first termination request
   ends the batch. Retain failures across points. The batch exit code is 3
   for a fatal request even at diagnostic level 0, and for `$error`.
   `$stop` and `$finish` end a successful run with code 0.
5. For file models, use `try_capture_persistent_state` after delivery.
   File tables that cannot save exact open handles must return an error.
   The generated state carries the host's UTF-8 checkpoint in a versioned
   suffix of the numerical event lanes. Other models keep their existing
   layout. Install a compatible fresh table and call
   `restore_analysis_continuation_state` to resume without repeating
   initializers, opens or writes.

## Persisted identities

Saved schematic bindings and transient checkpoints record these, and a build
checks them before reconstructing anything against its own catalog:

- `GENERATED_VERILOGA_DESCRIPTOR_ABI_VERSION` versions the descriptor
  contract, independently of checkpoint and stamp-workspace versions. It is
  what decides whether a persisted schematic binding can be reconstructed
  from the catalog a build contains.
- `GeneratedVerilogAAcceptedStateShapeIdentity` is the exact shape of a
  model's accepted dynamic state, and `GENERATED_PERSISTENT_STATE_VERSION`
  versions the persistent-state record a checkpoint carries.

## Feature flags

| Flag | Effect |
| :--- | :--- |
| `serde` | `Serialize`/`Deserialize` for the phase, task, integer-operation, packed-array and `$simparam` types; `rspice-veriloga` enables it |
| `faer-parallel` | Forwards to `rspice-matrix/faer-parallel` |

## Testing

```bash
cargo test -p rspice-veriloga-runtime
cargo run -p rspice-veriloga --bin rspice-veriloga-gen -- check-builtins
```

This crate's `Cargo.toml` and `src/` are inputs to the generator digest
recorded in the catalog's `manifest.txt`, so any change to them fails
`check-builtins` until the catalog is regenerated.

Licensed under the [RSpice License](../../LICENSE).
