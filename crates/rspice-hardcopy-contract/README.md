# rspice-hardcopy-contract

Page setup, pagination and print outcomes for RSpice. The project and
renderer share these types so they agree on the document, page dimensions
and output format. Physical lengths use integer micrometres.

## Print plans and sources

[`HardcopyPlan`](src/contract.rs) binds a specific document revision to
its page setup and content extent. A [`HardcopySourceSet`](src/sources.rs)
lists the sheets or panes of one document in print order. Validate a
deserialized set with `validate()` to check its members and digest.
A browser can print up to 64 members together.

## Entry points

1. Create an `ActiveHardcopySource` with `try_new`, supplying the document
   ID, revision, content digest, name, kind and scope.
2. Build a `HardcopySetup` with `try_new` or `try_new_with_schematic`.
   Use `HardcopyPlan::compile(source, setup, extent)` for a single layout
   or `compile_with_sections` for a list of sections.
3. Read the planned pages with `plan.pagination().pages()`. A plan allows
   up to 10,000 pages. The contract accepts raster resolutions from 72 to
   9,600 dpi. The renderer may impose a lower limit for a particular job.
4. Check the reported `HardcopyOutcome` with `outcome.validate(&plan)`.
   A spooler, browser or desktop application can accept a handoff without
   confirming that the printer produced any pages.

## Persisted records

The [project](../rspice-project/src/workspace.rs) remembers separate print
and export settings for each document in [`LastHardcopySetups`](src/contract/last_setups.rs).
Use `keep` to store a setup, `printed` to retrieve the last print settings
and `filed` for the last export settings.

The next job starts with the full page range and default print mapping.
Printer jobs reset to one copy with collation off. Loading a project skips
invalid individual setups so the remaining settings are still available.

## Boundaries

[rspice-hardcopy](../rspice-hardcopy) resolves documents and renders pages.
[rspice-app-hardcopy](../rspice-app-hardcopy) handles print dialogs and
interacts with the platform.

## Testing

```bash
cargo test --locked -p rspice-hardcopy-contract
```

The [contract tests](src/contract/tests.rs) cover mixed paper sizes,
stored settings, page counts, cancellation and print handoff.

Licensed under the [RSpice License](../../LICENSE).
