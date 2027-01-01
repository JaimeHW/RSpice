# rspice-ui-kit

The workbench, schematic editor and result viewers share these egui widgets,
themes and plotting tools. A widget reports what the user did. Its caller
decides whether to run a command or change a document.

## Panels and widgets

Use [panels](src/panels.rs) for section headers and property rows,
[widgets](src/widgets.rs) for controls and dialogs, and
[icons](src/icons.rs) for vector artwork. The kit and the
[print renderer](../rspice-hardcopy) share [font families](../rspice-fonts).
Desktop builds can fall back to installed fonts after the embedded faces.

## Entry points

- Apply the theme with `theme.apply(ctx)`. It installs the fonts on first
  use, sets egui styles and publishes the active colors and sizes. Read
  them in custom widgets with `tokens::Tokens::get(ui.ctx())`.
- For layout decisions based on the whole window, call
  `viewport::capture_root_viewport(ctx, rect)` before placing panels.
  Read the original bounds with `viewport::root_viewport_rect(ctx)`.
- Use `widgets::Dialog::new(title, primary).show(ctx, body)` for a
  `DialogChoice` or `widgets::CommandForm` for a form with labeled rows.
  [A result document form](../rspice-results-ui/src/create_document.rs)
  shows how to keep a draft between frames.

## Boundaries

The [plot module](src/plot.rs) draws strips from a `PlotSpec`. Reuse a
`DecimationCache` across calls to `plot::show` to avoid rescanning traces
on each frame. [rspice-results](../rspice-results) supplies axis scales,
number formats and sweep sampling. [rspice-results-ui](../rspice-results-ui)
chooses the signals and handles viewer interactions.

## Feature flags

- `plot` enables plotting and its result dependencies.
- `test-support` exposes [geometry probes](src/probe.rs) and a
  [CPU rasterizer](src/raster.rs). On native targets it also exposes
  `widgets::painted_runs` for checking text and clipping.

Both features are off by default.

## Testing

```bash
cargo test --locked -p rspice-ui-kit
cargo test --locked -p rspice-ui-kit --features plot
```

Use rasterized pixels to check geometry and the laid-out text to check
wording. The software rasterizer can miss fine strokes in a glyph.

Licensed under the [RSpice License](../../LICENSE).
