# rspice-design-model

Shared types and validation rules for cell views, buses, ports, symbols,
stimuli and drawing sheets. This crate has no dependencies on other RSpice
crates.

## Entry points

- **Cell views.** `cell_view::CellViewRef::default_top()` identifies
  `user/top/schematic`. When building a reference with `CellViewRef::new`,
  call `validate_cell_view_name_segment` on each user-supplied name. Each
  must contain at least one character and use only letters, numbers or
  underscores.
- **Buses and ports.** `bus::BusDeclaration::parse("DATA[7:0]")` preserves
  bit order. Declarations also accept `DATA<7:0>` and require at least two
  members with indices from 0 through 4095. Use `BusSlice` for a single
  member or range and `port::PortSpec` for a port's direction and width.
- **Symbols.** `symbol_geometry` defines shapes, text placement and bounds.
  `symbol_pin` defines electrical types, sides and pin styles.
- **Stimuli.** A `stimulus::StimulusId` survives a rename. Duplicating a
  stimulus gives it a new ID. `TestbenchSource` identifies a source by
  cell view and component ID for a per-test `StimulusChoice`.

## Drawing sheets

`DesignManagementCatalog` tracks sheets, cross-sheet ports, drawing formats
and annotations. `publish_reviewed_candidate` checks the expected revision
and validates the proposed catalog before applying it. Presentation changes
are saved even when they leave `semantic_digest` unchanged.

`custom_format(width_um, height_um, frame)` takes dimensions in micrometres.
Each edge must be between 50.8 and 2540 mm, with an aspect ratio of at most
20:1. `StartingFrame` controls margins, border and title block.

## Boundaries

[`rspice-design`](../rspice-design) owns schematic documents and resolves
hierarchy. [`rspice-app-sheets`](../rspice-app-sheets) provides the sheet
editor and [`rspice-hardcopy`](../rspice-hardcopy) renders the sheets.

## Testing

Dependent tests can enable `work-observation` for edit counters and
`test-support` for test constructors.

```bash
cargo test --locked -p rspice-design-model
```

Licensed under the [RSpice License](../../LICENSE).
