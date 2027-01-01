# rspice-veriloga-runtime

This crate defines the interface between [generated Verilog-A models](../rspice-veriloga-models/README.md)
and their hosts. It also supplies shared arithmetic, event handling and
operator histories for the [compiler backends](../rspice-veriloga/README.md#compilation-and-execution).

Generated packages depend on this runtime. Keep engine-specific code in
the [device adapter](../rspice-core-devices/src/device/veriloga_builtins.rs)
to avoid a dependency cycle.

## Embedding a model

1. Read the [`GeneratedVerilogAModelDescriptor`](src/descriptor.rs) for
   terminal order, parameters, internal nodes, branches, outputs and the
   matrix locations the model can write.
2. Pass `GeneratedParameterAssignment` values with the correct
   `GeneratedParameterOrigin`. Model-card and instance assignments have
   distinct scope. The distinction affects `$param_given`. Validate
   finite values, declared bounds and exclusions.
3. Populate `GeneratedEvalContext` for each evaluation. Write static
   and reactive contributions through `GeneratedStamper` and
   `GeneratedReactiveStamper`.
4. Keep [integration](src/integration.rs), [events](src/event_control.rs)
   and [transport delays](src/transport_delay.rs) tied to accepted history.
   A retry replaces the trial state. Commit the histories and publish
   side effects only after accepting the point.

For a solver with a positive minimum step, pass that step to
[`decide_crossing_at_resolution`](src/event_control.rs) so crossing probes
leave enough time to reach the event. See the
[compiler's host example](../rspice-veriloga/README.md#embedding-generated-models)
for parameter defaults, filter events and transition corners.

### Node tolerances

Descriptor ABI 9 adds `node_tolerances`, ordered by local node index with
terminals first. [`NatureTolerances`](src/descriptor.rs) stores independent
absolute limits for potential and flow. An absent bound leaves host policy
in effect. Zero requests a purely relative test.

Use `NatureTolerances::valid_layout` to check indices and bounds.
`tighten` takes the smaller supplied bound for each quantity when bindings
share a physical node. Keep mathematical state nodes out of electrical
shunts, voltage clamps and physical tolerance assignments.

## Generated control and file tasks

A standalone host calls
`dispatch_accepted_analog_tasks(instance, model, Some(&mut callback))`
for generated control and file output. The
[task tests](../rspice-veriloga/tests/canonical_device/tasks.rs) exercise
this interface.

1. For file operations, install one [`AnalogFileTable`](src/analog_files.rs)
   per instance with `set_analog_files` before initialization or restore.
   The host controls paths, descriptors and storage. Stage creation and
   truncation until acceptance. Numerical probes operate on a copy.
2. Dispatch accepted initialization effects once before speculative
   snapshots. At subsequent points, enable task recording, validate every
   participating instance and apply acceptance before dispatch. A missing
   callback returns an error and leaves the accepted queue intact.
3. Deliver calls in order using the recorded arguments. Format `$fdisplay`,
   `$fwrite`, `$fstrobe` and `$fmonitor` in the host. Call `event.files.deliver`
   with the first argument converted to a `u32` descriptor and the formatted
   text. Pass `None` for `$fclose` and call `event.files.flush` for `$fflush`.
   Report delivery errors and drain `take_analog_file_warnings`.
4. Inspect [`GeneratedTaskStatus`](src/analog_effects/generated.rs).
   Stop on the first termination request and preserve failures across
   points. `$error` fails the batch without requesting termination.
   `$fatal` stops it with code 3 even at diagnostic level zero.
   `$stop` and `$finish` give code 0 if no failure occurred.
5. After delivery, call `try_capture_persistent_state`. A file table must
   save the exact open handles or return an error. Install a compatible
   fresh table before `restore_analysis_continuation_state` to avoid
   repeating initializers, opens or writes.

Use [runtime execution](../rspice-core/tests/veriloga_system_tasks.rs)
for `$debug`, `$fdebug`, `$fscanf`, `$fgets` and other file or string reads.

## Persisted identities

Saved bindings and transient checkpoints have separate compatibility checks.

| Identity | What it covers |
| --- | --- |
| `GENERATED_VERILOGA_DESCRIPTOR_ABI_VERSION` | Reconstructing saved schematic bindings against the compiled catalog |
| `GeneratedVerilogAAcceptedStateShapeIdentity` | Exact shape of the model's accepted dynamic state |
| `GENERATED_PERSISTENT_STATE_VERSION` | Layout of the persistent state in a transient checkpoint |

## Feature flags

The default build enables no optional features. `serde` adds serialization
for shared types and `faer-parallel` forwards to [`rspice-matrix`](../rspice-matrix/README.md).
`test-support` exposes helpers for dependent test suites. `vm-census` counts
interpreter evaluations for backend checks.

## Testing

From the repository root, run the runtime tests and check the generated catalog.

```bash
cargo test -p rspice-veriloga-runtime
cargo run -p rspice-veriloga --bin rspice-veriloga-gen -- check-builtins
```

The generator tracks this crate's `Cargo.toml` and `src/` tree.
After changing either, [regenerate the catalog](../rspice-veriloga/README.md#generating-the-built-in-device-models)
and repeat the check.

[RSpice License](../../LICENSE)
