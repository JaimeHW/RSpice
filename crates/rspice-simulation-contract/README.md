# rspice-simulation-contract

This crate defines the analysis plans, settings and worker messages shared
by the RSpice application. [rspice-project](../rspice-project) saves the
setup. [rspice-simulation](../rspice-simulation) prepares and executes runs.

## Build a plan

`SimulationPlan::new()` starts with an enabled transient analysis. Use
`SimulationPlan::empty()` to choose the first analysis yourself.

```rust
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::plan_model::SimulationPlan;

let mut plan = SimulationPlan::empty();
let (id, _) = plan.insert(AnalysisKind::OperatingPoint).unwrap();
let frozen = plan.freeze().unwrap();
assert_eq!(frozen.instances()[0].id(), id);
```

Each insertion returns an instance ID and a lifecycle receipt. Use
`edit(id, |draft| ...)` to update that instance. Changing its analysis
kind in place fails and leaves the plan unchanged.

Dependencies refer to specific instances. For example, an FFT needs a
transient to supply its samples. A draft can retain a missing dependency,
but `freeze()` rejects the plan until the issue is resolved.

- Use `bind_dependency(dependent, prerequisite_kind, target)` to choose
  an existing instance.
- Use `insert_with_prerequisites` to add an analysis and prepare its
  dependencies together. Check the second return value for any unresolved
  prerequisite. Use `insert_with_prerequisites_with_context` when the
  prerequisite depends on the circuit's sources.
- Inspect `validation_issues()` before dispatch. A frozen plan contains
  only enabled instances and records the plan ID and revision.

See the [plan tests](src/plan_model/tests.rs) for dependency repair,
cloning and validation examples.

## Choosing a type

| Task | API |
| --- | --- |
| List analysis kinds and read saved identifiers | [`AnalysisKind`](src/analysis_kind.rs) provides `ALL`, `stable_id` and `from_stable_id`. |
| Edit a project's setup | [`SimulationSetup`](src/setup_state.rs) serializes as a [`SimulationSetupDocument`](src/setup_document.rs). |
| Represent an editable instance | [`AnalysisDraft`](src/analysis_draft.rs) holds the inputs for that analysis kind. |
| Describe an analysis in a multi-run job | [`AnalysisSpec`](src/analysis_spec.rs) provides typed settings and `validate()`. |
| Generate a classic SPICE analysis card | [`AnalysisConfig`](src/config.rs) provides `validate()` and `to_spice()` for its supported analyses. |

## Worker wire contract

The application and [browser worker](../rspice-worker) check the request
and response versions separately. Deploy matching builds. The
[protocol definitions](src/worker_protocol.rs) record changes to
`WORKER_REQUEST_TRANSPORT_PROTOCOL` and `WORKER_RESPONSE_TRANSPORT_PROTOCOL`.

[`WorkerF64Series`](src/worker_transport.rs) holds inline values or a buffer
index and length. Waveforms that share a result axis can reuse its buffer.
`try_f64_buffer` reports the requested byte count on allocation failure.

## Testing

```bash
cargo test -p rspice-simulation-contract
```

Dependent tests can enable `test-support` for test accessors or
`derivation-test-observation` for per-thread counts of plan computations.

[RSpice License](../../LICENSE)
