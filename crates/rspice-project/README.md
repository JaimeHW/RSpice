# rspice-project

Reads, validates and saves RSpice projects. `ProjectFile` holds the project
data. `lifecycle::ProjectLifecycle` tracks the last accepted version, unsaved
changes and the active save or replacement transaction.

## Entry points

| Task | API |
| :--- | :--- |
| Read a stream | `persistence::ProjectRead::read(reader, source_path)?.decode()` |
| Read data in memory | `persistence::ProjectBytes::from_bytes(bytes)?.decode(source_path)` or `decode_project_text(contents, source_path)` |
| Write a stream | `project.savable()?.write_to(writer)` |
| Serialize in memory | `serialize_project_file(&project)` for JSON or `persistence::serialized_project` for bytes and their SHA-256 digest |

Supply the project file path when available. Linked model files can use
paths relative to the project folder, `$NAME/...` paths or absolute paths.
`ProjectExecutionContext::read_path_variables` resolves variables using
Preferences first, then the environment.

## Project file contract

A project is a UTF-8 JSON document, pretty-printed with a trailing newline.
The digest covers the exact bytes. Desktop I/O streams the file. The browser
accepts up to 4 GiB minus one byte.

| Record | What the reader expects |
| :--- | :--- |
| `version` | The current version is 1.0.0. The major version must match. |
| `workspace.project` | A project ID and the exact descriptor schema (`PROJECT_DESCRIPTOR_SCHEMA_VERSION`, currently 2). |
| `workspace` | Open views, schematics, sheets, configurations, simulation plan data, decks, project sources and stimuli. `last_hardcopy_setups` remembers print and export settings. Up to 1,024 visualization documents store plot settings separately from run data. |
| `libraries` | The catalog, selection and references. Referenced libraries keep their contents in their own folders. |
| `execution_context` | Optional simulation and model inputs. When present, the schema must match `PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION` (currently 40). |
| `simulation_results`, `result_signal_sets` and `result_expressions` | Saved runs, signal sets and the calculator's kept expressions. Empty collections are omitted. |

Check `load_repairs` and `simulation_results_warning` after opening. A run
that fails validation can be excluded from the displayed history and
retained separately until the history is cleared. These warnings describe
the current load and are never written back.

Recovery checkpoints and their copies can include `unsaved_library_files`
and `unsaved_model_edit`. A save can also preserve pending library edits
when a referenced folder is unavailable.

## Saving changes

1. Establish the baseline with `ProjectLifecycle::accept_content`.
   `dirty_documents` compares document fingerprints against that baseline.
2. Use `ProjectWorkingSet::capture` with `SnapshotSessions`. Choose
   `SnapshotContent::Committed` for saves and `Current` to include live edits
   when comparing or running a design.
3. `begin_save` allows one transaction at a time. For a results-only save,
   `AcceptedProject::results_candidate` updates the baseline's runs, signal
   sets, visualization documents and project revision while leaving out
   unrelated edits.

On desktop, `persistence::native::NativeSaveDestination` checks for external
changes and writer conflicts before publishing. Browser saves use binding
receipts to verify the destination and generation for the origin private
file system (OPFS) or an external file.

## Boundaries

[`rspice-project-contract`](../rspice-project-contract) defines the descriptor
and libraries. [`rspice-formats`](../rspice-formats) handles retained results,
re-exported here as `results`. Simulation plans and page setups come from
[`rspice-simulation-contract`](../rspice-simulation-contract) and
[`rspice-hardcopy-contract`](../rspice-hardcopy-contract).
[`rspice-app-services`](../rspice-app-services) connects project persistence
to the desktop and browser.

## Feature flags

`library-test-fixtures` and `test-support` enable test helpers.
`document-fingerprint-observation` counts full fingerprint passes.

## Testing

```bash
cargo test --locked -p rspice-project
```

Licensed under the [RSpice License](../../LICENSE).
