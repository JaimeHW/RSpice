# rspice-vocabulary

Shared names, identities and input rules for the editor, project files and
result viewers. This crate has no GUI or simulation runtime.

## Match a drawing to a probe

Store [instance paths](src/hierarchy_path.rs) as `/` for the root or
`/amp/X2` for a nested instance. The engine uses the names written into
the netlist. For example, an instance drawn as `amp` becomes `Xamp` on
the subcircuit card.

```rust
use rspice_vocabulary::hierarchy_path::InstancePath;

let drawn = InstancePath::parse("/amp/X2").unwrap();
assert_eq!(drawn.engine_name_for("out").unwrap(), "xamp.x2.out");
let scope = InstancePath::parse("xamp:x2").unwrap();
assert!(drawn.same_engine_scope(&scope));
```

Use `fold_key()` for case-insensitive lookup of drawn paths. To match a
scope from the engine to a drawing, use `same_engine_scope` or `resolve_drawn`
so that prefixes are handled correctly. Engine names require ASCII.

Use [`raw_probe::validate_raw_probe`](src/raw_probe.rs) for a complete
expression such as `V(out,ref)`, `I(V1)`, `@m1[id]` or `@x1[vdiff]`.
Use `parse_probe_target` for a single name such as `x1.out`.

## Read a field

Pass the text, field kind, presentation policy and platform locale to
[`parse_ui_quantity`](src/quantity/parse.rs). Get the policy from
`UnitsPreferences::presentation_policy`. Time fields return seconds,
frequency fields hertz, temperature fields kelvin and angle fields radians.

In an `EngineeringScalar` field, `1M` means a million under `StrictRspice`
and 0.001 under `ClassicSpiceCompatibility`. Use `1Meg` for a million
under either policy. These preferences apply only to interactive fields.
They leave deck parsing and stored results unchanged.

## Track identity across edits

- [Product IDs](src/product.rs) identify projects, runs and datasets.
  They reject the nil UUID.
- [`SourceRevision`](src/source_revision.rs) lets a cache retain a clone
  and compare it with the owner's revision after `advance()`.
- [`CanonicalWriter`](src/canonical.rs) computes a reproducible `ContentDigest`.
  Start with a domain, write fields in a fixed order and call `finish()`.
  Sort unordered collections before writing them.
- Bind a [`SourceDiagnostic`](src/diagnostics/source.rs) to the document,
  revision and validation run with `bind_validation`.

Run `cargo test --locked -p rspice-vocabulary` from the workspace root.

Licensed under the [RSpice License](../../LICENSE).
