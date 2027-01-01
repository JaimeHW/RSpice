# rspice-model-library

This crate tracks the model sources a project uses, which definition each
component selects, and the model cards a simulation receives. It also holds
process corners, editable project models, model-bound symbols and datasheet
curves. For the bundled SPICE and Verilog-A sources, see [Device models](../../models/README.md).

## Which definition wins?

[`ModelLookup::find`](src/lookup.rs) searches for a model card or subcircuit
in this order, using the first source that defines the name.

1. The source the component explicitly names, if any.
2. Models authored in the project.
3. The project's active model files in their listed order.
4. The RSpice library.

The result records the selected source in `found` and other matches in
`also_defined_in`. Two files can define the same name. To investigate an
unexpected result, check the component's source, active sections and file
order. For a binned family the selected provider supplies the whole family,
so the run cannot mix bins from different providers.

[`ModelCatalog`](src/catalog.rs) stores each `ModelLibrary` by name.
`add_library` appends a new library or replaces an existing one in place.
Use `library_order` for lookup order and `libraries_sorted` for display.

## Entry points

- **Import files.** Call [`source_bundle::prepare`](src/source_bundle.rs)
  with a display name, optional root member, files, optional section and
  import limits. Supply the root explicitly when the input is ambiguous.
  `hdl_inputs()` exposes the sources for HDL processing. Pass the resulting
  include edges to `into_model_library`. Only files reachable from the root
  contribute to the retained bundle.
- **Identify a source.** [`ModelSourceAuthority`](src/library.rs) distinguishes
  external files, retained imports and project-owned models. Check this field
  before editing. `model_library_source_digest` identifies a library's source.
- **Choose a process corner.** Use [`RetainedClosure::expansion_blocker`](src/corner_expansion.rs)
  to check whether the selected sections are available for that corner.
- **Prepare a run.** [`ModelExecutionPlan::try_new`](src/execution.rs) takes
  `selected_library_corners`, materialized bindings in lookup order and a
  reference to `NamedModelSources`. It resolves duplicate definitions and
  exposes the selected `bindings()`, `model_cards()` and `digest()`.

## Boundaries

[`rspice-core-netlist`](../rspice-core-netlist) parses SPICE and Spectre
libraries. [`rspice-simulation`](../rspice-simulation) prepares sources for
execution, [`rspice-design`](../rspice-design) builds symbols for schematics,
and [`rspice-app-models`](../rspice-app-models) implements the Models workspace.

## Feature flags

- `catalog-test-observation` exposes the per-thread `CATALOG_LIBRARY_SERIALIZATIONS`
  and `CATALOG_SORTS` counters for performance tests.
- `test-support` enables test helpers for dependent crates.

## Testing

From the workspace root, run the full suite or just the lookup tests.

```bash
cargo test --locked -p rspice-model-library
cargo test --locked -p rspice-model-library --lib lookup::tests::
```

Licensed under the [RSpice License](../../LICENSE).
