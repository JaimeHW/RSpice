# rspice-results-ui

The egui viewers display simulation results as waveforms, tables, spectra,
RF charts and statistical plots. The [Results workspace](../rspice-app-results)
selects the run and dataset, checks whether they are current and saves
document edits.

## Viewer state

[`ResultViewerState`](src/session.rs) keeps the active viewer, selected
page and pane, cursor tools and other local display choices. Page and pane
selection use document identities so switching documents preserves the
reader's place.

## Entry points

- For waveform plots, tables and readouts, [`waves::build_models`](src/waves/projection.rs)
  produces `StripModel` values for the selected runs, and
  `waves::build_models_over` where some of them lay only chosen signals
  over the first. Reuse
  [`ModelsCache`](src/waves/cache.rs) across frames and invalidate it
  when the source changes. See the
  [workspace integration](../rspice-app-results/src/workbench/documents/result_document/waves/model_cache.rs).
- To add a viewer with an inspector, see `show` and `right_panel` in the
  [Smith chart](src/smith_chart/view.rs) or [FFT viewer](src/fft/view.rs).
- To create a result document, pass a `CreateResultDocumentDialogState`
  draft and `CreateDocumentChoices` to [`create_document::show`](src/create_document.rs).
  It returns a `DialogChoice`. The [host](../rspice-app-results/src/workbench/documents/result_document/create_document.rs)
  checks that the selected run, analysis and signals still exist before saving.

## Boundaries

Keep source data, calculations and saved visualization documents in
[rspice-results](../rspice-results). Use [rspice-ui-kit](../rspice-ui-kit)
for shared plot drawing and controls. Display labels can use the spelling
from a schematic, but selections and requests must keep the result's
original signal names.

## Feature flags

`test-support` exposes viewer fixtures and cache counters for integration
tests and enables the test helpers in `rspice-results`.

## Testing

```bash
cargo test --locked -p rspice-results-ui
```

Licensed under the [RSpice License](../../LICENSE).
