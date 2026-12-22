# Device models

The model libraries and model-format documents bundled with the repository.

## `spice/`

`spice/functional/lib/functional.lib` is the RSpice-authored functional part
library, the parts placed from the Component shelf, compiled into every build.
RSpice ships no SPICE model card: a diode, transistor or FET with no chosen
model runs the standard SPICE defaults. The repository carries no third-party
SPICE model libraries.

## `veriloga/`

Verilog-A sources for the `rspice-veriloga` compiler.
[`constants.vams`](veriloga/constants.vams) and
[`disciplines.vams`](veriloga/disciplines.vams) are the standard support
headers compact models include.

[`veriloga/cmc/`](veriloga/cmc/) holds the redistributable Compact Model
Coalition packages under their upstream package directory names, each keeping
its upstream source layout and its bundled license and notice files.
[`veriloga/cmc/PROVENANCE.md`](veriloga/cmc/PROVENANCE.md) records where each
one came from. The root [`NOTICE`](../NOTICE) summarizes third-party
attribution; the package-specific license files remain authoritative. OMI
packages are not shipped here: they are not ordinary Verilog-A model packages
and their terms are not covered by this tree's redistribution review.

These CMC sources are the canonical inputs to the Verilog-A to Rust generator,
not a staging area for hand-written native ports. The generated artifacts are
checked in under
[`crates/rspice-veriloga-models/`](../crates/rspice-veriloga-models/), whose
`manifest.txt` records the digest of the source tree they were generated from;
each generated device compiles in behind its own `veriloga-model-*` feature.
Attribution stays with the sources here and with the root `NOTICE`.

[`veriloga/behavioral/`](veriloga/behavioral/) holds RSpice's own behavioral
modules, one folder each: source to load, read and copy, with the closed forms
they are held to in `crates/rspice-core/tests/veriloga/behavioral_library.rs`.
They are compiled when a design uses them, as a project's own module is, and
are not among the models generated into RSpice.

The other directories under `veriloga/` are non-CMC Verilog-A packages.
Discovery treats every module-bearing `.va` file under `veriloga/` as a
candidate model source, takes its package identity from the first two
directories of its path (for example `cmc/PSP104.1.0_vacode`), and scopes
include directories to that package. A folder that holds a file named
`.rspice-veriloga-skip`, as `veriloga/behavioral/` does, is left out.

No root-level BSIM4 Verilog-A source is bundled. Native BSIM4 v4.8 is
implemented in `rspice-core` for MOS `LEVEL=14/54`.
