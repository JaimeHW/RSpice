# SPICE model library

RSpice's SPICE model packs. Every pack in this tree is authored by the RSpice
project; the repository carries no third-party SPICE model libraries.
Verilog-A compact models live separately in [`models/veriloga/`](../veriloga/).

## Layout

```
models/spice/
  SHIPPING.toml       sole product-shipping allowlist
  SHIPPED-PACKS.tsv   generated runtime index for allowed packs
  SHIPPED-CATALOG.tsv generated runtime part index for allowed packs
  MANIFEST.toml       generated pack index of this tree
  PACKS.tsv           generated pack index in runtime TSV form
  CATALOG.tsv         generated part index of this tree
  LICENSE-AUDIT.tsv   generated per-file restriction findings
  functional/         RSpice-authored functional parts compiled into the binary
```

`functional` holds `lib/` with the functional parts placed from the Component
shelf. It is compiled into RSpice rather than shipped as a pack, and
`SHIPPING.toml` names no pack: RSpice ships no model library of its own. A
diode, transistor or FET with no chosen model runs the standard SPICE
defaults, an empty card of its type that the engine supplies wherever the deck
defines no model of that name.

## Licensing

Every pack here is tier `own`: authored by the RSpice project and covered by
the repository LICENSE. The index machinery still carries the full license
vocabulary (`permissive`, `copyleft`, `ambiguous`, `own`), because imported
user content and packs added later can carry licences this tree does not
exercise, and because `redistributable` (the shipping decision) is recorded
per pack rather than inferred from the tier.

`SHIPPING.toml` is the sole product allowlist. Repository presence does not
grant shipping authority; release tooling fails closed on any pack it does not
name.

```bash
python tools/models/license_audit.py
```

scans every file under this tree for restriction language and writes
`LICENSE-AUDIT.tsv`, one row per finding. For an all-authored tree the expected
result is zero findings, and CI fails if it ever reports one. The audit exists
so that a card pasted in from an outside source cannot slip restriction terms
into the shipped library unnoticed.

## Working with the tree

```bash
python tools/models/license_audit.py
python tools/models/build_manifest.py
```

Regenerates `MANIFEST.toml`, `PACKS.tsv`, and `CATALOG.tsv`, plus the
allowlisted `SHIPPED-PACKS.tsv` and `SHIPPED-CATALOG.tsv`. All are committed,
and `--check` fails when any has drifted. This runs in CI and needs no network.
Regenerate in dependency order: the catalog's per-file `restricted` column is
joined from the audit.

Normal product discovery reads only the two shipped indexes. The full indexes
describe the whole tree for developer tooling; `SHIPPING.toml` selects the
product subset, and the shipped indexes are derived in the same render pass so
they cannot drift.

The generators write LF explicitly and `.gitattributes` pins it, so
regenerating on Windows and Linux produces identical output.

## Packaging notes

Native release packaging copies only `SHIPPING.toml`, the two shipped indexes,
and the allowlisted pack directories, of which there are none. Browser and
mobile builds receive the same functional source through `rspice-core`; they
do not carry a separate pack tree.
