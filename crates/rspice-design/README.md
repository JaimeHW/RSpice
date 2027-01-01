# rspice-design

RSpice's schematic data model and analysis library. It resolves cell
instances, extracts the nets shared by the editor and netlist generator,
and checks electrical design rules.

## Entry points

### Edit a schematic

`schematic::document::SchematicDocument` holds the drawing, including
components, wires, labels, buses, taps, junctions, probes and annotations.
`schematic::owned::Schematic` adds editing, identity allocation and undo
history. Group edits with `begin_operation` and `end_operation` for a
single `undo` or `redo`.
`cancel_operation` restores the state before the outermost operation.

Use `schematic::component_type::ComponentType::ALL` to enumerate component
kinds, `schematic::component_palette` to find placeable parts and
`properties::PropertyCatalog` to inspect their fields.

### Resolve and check a hierarchy

1. Call `hierarchy::resolve_hierarchy(context, root, configuration)` to get
   the resolved bindings and execution plan. The resolution shows where an
   instance used a configured view and where it fell back to another view.
2. Build a `hierarchy::HierarchySource` with `from_workspace(libraries, buffers)`
   for the current drawing. For a configured run, use
   `from_design_projection(libraries, projection)` to keep the plan fixed.
   `projection::ProjectionContext::inspect_design_projection` can succeed
   even when the hierarchy cannot run. Check the resolution first.
3. Call `connectivity::extract_with_hierarchy(schematic, Some(&hierarchy))`
   for nets, including ports, bus taps, labels and ground connections.
4. Call `drc::run_check_with_hierarchy(schematic, &hierarchy, DrcConfig::default())`
   on a buffer in the hierarchy. For a copy, use `drc::run_check_of_cellview`
   to identify the cell view explicitly. Check `DrcResult::completed` before
   publishing findings from an interruptible check.

## Common design tasks

| Task | Where to start |
| :--- | :--- |
| Resolve a symbol | `symbol_resolver::SymbolResolver::new(libraries, buffers)` and `resolve_binding` find an authored or generated symbol and report pin diagnostics. |
| Import a schematic | `foreign_schematic` reads LTspice `.asc`, QSPICE `.qsch` and KiCad `.kicad_sch` files. Review the import notices for unsupported features. |
| Work with SPICE text | `deck::ProjectDeck` references a file or stores text and includes. `netlist_document` provides `NetlistDocument` for generated text, plus include outlines and search for all netlists. |
| Track source dependencies | `project_sources::ProjectSourceRegistry` keeps UTF-8 source files and their dependencies under portable logical paths. |
| Inspect a source waveform | `StimulusLibrary::driven` resolves the source's local settings or the shared stimulus it follows. Use `drive_of` to detect a missing stimulus. |

## Boundaries

[`rspice-design-model`](../rspice-design-model) defines shared types.
[`rspice-schematic-editor`](../rspice-schematic-editor) handles canvas
drawing and gestures. [`rspice-project`](../rspice-project) saves projects.
[`rspice-simulation`](../rspice-simulation) generates netlists and waveforms.

## Feature flags

- `symbol-artwork` embeds the [component SVGs](../../assets/component_symbols).
  Load them with `symbol_artwork::SymbolLibrary::load_embedded`.
- `generated-veriloga-catalog` enables built-in Verilog-A models in
  `rspice-core` and `rspice-core-devices`.
- Tests can enable `symbol-test-observation` and `work-observation` for
  counters, or `schematic-test-fixtures` and `test-support` for helpers.

## Testing

```bash
cargo test --locked -p rspice-design
cargo test --locked -p rspice-design --features symbol-artwork,generated-veriloga-catalog
```

Licensed under the [RSpice License](../../LICENSE).
