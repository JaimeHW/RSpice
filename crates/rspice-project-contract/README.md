# rspice-project-contract

`ProjectDescriptor` identifies a project and its top cell view.
`ProjectLibraries` records the library catalog, revision, selected library,
cell and view, and references to external libraries. Both types are
available at the crate root.

## Entry points

- Create a descriptor with `ProjectDescriptor::new(name, root_library, top_cell)`
  and call `validate`. `top_reference` returns its library, cell and view.
  Relative include paths use the project file's directory as their base.
- A saved descriptor requires schema version 2
  (`PROJECT_DESCRIPTOR_SCHEMA_VERSION`) and a non-nil `ProjectId`.
  Saving preserves the ID. `fork_copy` creates a new ID and keeps the
  revision so copied runs can still refer to it.
- Start a catalog with `ProjectLibraries::with_primitives()`. This creates
  an empty `user` library. Primitive parts come from the component palette.
  A `LibraryReference` defaults to read-only access and records each file's
  revision and digest so the project can detect external edits.

## Editing libraries

Use `edit_library` for a revisioned edit. For a change in library
membership, call `prepare_library_mutation` on the descriptor with the
current library revision. Apply the catalog change, then pass the prepared
mutation and the new library revision to `publish_library_mutation`.
The library revision must advance and the project revision must stay
unchanged until publication.

## Boundaries

[`rspice-design`](../rspice-design) implements libraries, cells and views.
[`rspice-project`](../rspice-project) re-exports these project records and
handles file I/O and saves.

## Feature flags

`library-test-fixtures` exposes `get_library_mut` for tests that bypass edit
transactions and enables `rspice-design/schematic-test-fixtures`.

## Testing

```bash
cargo test --locked -p rspice-project-contract
```

Licensed under the [RSpice License](../../LICENSE).
