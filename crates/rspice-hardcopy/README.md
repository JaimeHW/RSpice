# rspice-hardcopy

This crate turns schematics, symbols and simulation results into printable
pages. It produces PDF, PDF/A-2b, SVG, PNG, TIFF, HTML for printing and
native printer rasters. It runs without a window or a printer connection.

## Document rendering

The [source adapters](src/sources.rs) capture a document's revision,
contents and physical size in a `ResolvedHardcopyDocument`.
The [renderer](src/render.rs) checks that the source and size still match
the plan before rendering. It returns PDF/A-2b only after Krilla validates
the document.

## Entry points

1. Resolve the source with `resolve_schematic_source`, `resolve_symbol_document`,
   `resolve_results_sheet` or `resolve_results_strips` in `sources`.
   Use `resolve_all_schematic_sheets` for a drawing with multiple sheets.
2. Get the extent and sections from `content_extent_for_setup` and
   `hardcopy_sections_for_setup`, passing `setup.schematic()` to both.
   Call `HardcopyPlan::compile` for an empty section list or
   `HardcopyPlan::compile_with_sections` otherwise. See the
   [print dialog](../rspice-app-hardcopy/src/workbench/app/dialogs/hardcopy.rs).
3. Use `render::HardcopyRenderer::render_preview_pages_resolved` for
   zero-based preview pages. Use `render_resolved` for export or
   `printer_pages_resolved` for a native printer job.

[`JobLimits`](src/render/limits.rs) controls the rendering budget. Browsers
use fixed limits. On desktop, `JobLimits::for_machine` uses half the
installed memory when known. The desktop renderer can use installed fonts
for characters missing from the [embedded fonts](../rspice-fonts).

## Boundaries

[rspice-hardcopy-contract](../rspice-hardcopy-contract) defines page setup
and pagination. [rspice-app-hardcopy](../rspice-app-hardcopy) manages
dialogs, printing and saving files.

The [browser worker](../rspice-worker) calls [`worker::execute_request`](src/worker.rs)
for source resolution, preview and export. Multi-page SVG and PNG exports
can travel as a single ZIP. `worker::decode_packaged_publication` checks
the ZIP and its manifest against the plan and source.

## Testing

```bash
cargo test --locked -p rspice-hardcopy
```

The [trace resolution](tests/print_resolution.rs) and
[printer memory](tests/printer_pages.rs) tests run in separate binaries
so each can measure its own allocations.

Licensed under the [RSpice License](../../LICENSE).
