# rspice-results

Measurements, waveforms and visualization documents shared by the simulator,
CLI and viewers. The default build supports calculations on existing data.
Enable `engine-evidence` for simulation runs, analysis results, stored
transients and result digests.

## Work with samples

Use [`RetainedWaveform`](src/waveform/retained.rs) for the samples of one
signal. `RetainedTrace` adds a display color and visibility. A missing unit
means the producer did not specify one. Use `"1"` for a known dimensionless
quantity.

[`WaveformInterpolator`](src/interpolation.rs) accepts strictly increasing
or decreasing coordinates. The default is linear interpolation. Sampling
outside the axis returns an error, while sampling across a gap returns NaN.

```rust
use rspice_results::interpolation::WaveformInterpolator;

let time = [0.0, 1.0, 2.0];
let volts = [0.0, 5.0, f64::NAN];
let trace = WaveformInterpolator::new(&time, &volts).unwrap();
assert_eq!(trace.interpolate_at(0.5).unwrap(), 2.5);
assert!(trace.interpolate_at(1.5).unwrap().is_nan());
assert!(trace.interpolate_at(3.0).is_err());
```

## Evaluate a waveform expression

Call [`calculator::parser::try_parse`](src/calculator/parser.rs) with the
expression and a function for parsing numeric literals. Pass the result to
[`calculator::evaluator::evaluate`](src/calculator/evaluator.rs) with a
`WaveformsContext` over the analysis traces. A custom `EvaluationContext`
can also supply digital events, cursors and markers.

| Expression | Interpretation |
| --- | --- |
| `V(out)/V(in)` | Linear gain. A zero input leaves a gap in the trace. |
| `db(V(out)/V(in))` | A voltage ratio of 0.5 gives about −6.02 dB. |
| `integ(I(c1))` | Running trapezoidal integral. A gap contributes no area and the sum resumes at the next valid sample. |
| `median(V(out))` | Weights the piecewise-linear trace by its defined span on the x-axis, so extra samples around an edge do not skew the result. |
| `pulseWidth(V(clk),0.5,"high",1)` | The first high pulse at a 0.5 threshold. A gap during that pulse makes its width unavailable. |

In Waves, `analog(D(code))` reads the active analysis's event history.
Signed buses use two's complement. An X or Z bit leaves a gap. Integers
above 2⁵³ in magnitude can lose precision, so use the digital lane to
inspect the exact bits. Select the run first for a digital probe.
Cross-run expressions such as `V(out) - V(out)@baseline` work with
[bound waveform datasets](src/calculator/retained.rs).

## Keep a run or edit a view

With `engine-evidence`, [`SimulationRun`](src/run.rs) records a run and
[`AnalysisResult`](src/analysis_result.rs) holds a single analysis.
`result_digest::dataset_content_digest` identifies the ordered analysis
data independently of wall-clock metadata.

Start a [`VisualizationDocument`](src/visualization_document.rs) with a title
and at least one immutable dataset. Apply edits with
`transact(expected_revision, edits)`. A failed transaction leaves the
document unchanged. Use `transact_with_undo` to retain the undo step.

See [rspice-formats](../rspice-formats) for file import and export,
[rspice-results-ui](../rspice-results-ui) for viewers and
[rspice-simulation](../rspice-simulation) for running analyses.

## Tests

```sh
cargo test --locked -p rspice-results
cargo test --locked -p rspice-results --features engine-evidence
```

Licensed under the [RSpice License](../../LICENSE).
