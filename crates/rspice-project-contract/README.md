# rspice-project-contract

The project's own identity records: `ProjectDescriptor` and
`ProjectLibraries`, the library catalog as a project file stores it.
`rspice-project` persists them, `rspice-simulation` reads the descriptor when
it prepares a run and `rspice-hardcopy` carries a library snapshot to resolve
a schematic's symbols for print. `tools/ci/check_app_crate_dependencies.py` refuses
`rspice-simulation`, `rspice-worker` and this crate any path to
`rspice-project`, so these records live here, where execution and hardcopy can
read them without linking the project file and its save lifecycle. The check
allows this crate only `rspice-vocabulary` and `rspice-design` among the
application crates, and refuses egui,
eframe, winit, wgpu and rfd in its closure.

## What's in here

- **`descriptor`**: `ProjectDescriptor`, with the stable `ProjectId`, logical
  revision, name, root library and top cell, include search paths and the
  RSpice Cloud publication binding. Versioned by
  `PROJECT_DESCRIPTOR_SCHEMA_VERSION` and
  `PROJECT_CLOUD_PUBLICATION_BINDING_SCHEMA_VERSION`.
- **`libraries`**: `ProjectLibraries`, the governed `LibraryCatalog` plus
  the persisted selection and filter fields, serialized in the project file's
  existing `libraries` layout; the initial user library.

## Boundaries

- The project file, its migration and its save lifecycle belong to
  [`rspice-project`](../rspice-project), which re-exports this crate.
- Libraries, cells, views and their mutations belong to
  [`rspice-design`](../rspice-design).

## Entry points

- `ProjectDescriptor::new(name, root_library, top_cell)`, then `validate`.
- `ProjectDescriptor::prepare_library_mutation`, then
  `publish_library_mutation` once the catalog change has been applied, for
  the project revision the change takes.
- `ProjectLibraries::with_primitives` for a new project's catalog;
  `edit_library` for a revisioned library edit.

## Feature flags

| Flag | Effect |
| :--- | :--- |
| `library-test-fixtures` | Exposes `ProjectLibraries::get_library_mut`, direct mutable access that bypasses library edit transactions, and enables `rspice-design/schematic-test-fixtures`. Reached through `rspice-project/library-test-fixtures` from `rspice-app`'s dev-dependency |

## Testing

```bash
cargo test -p rspice-project-contract
```

Licensed under the [RSpice Personal Use License](../../LICENSE).
