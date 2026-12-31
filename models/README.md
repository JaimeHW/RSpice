# Device models

The model libraries and model-format documents bundled with the repository.

## `spice/`

`spice/functional/` is the RSpice-authored functional part library, the parts
placed from the Component shelf, one file per group of parts and compiled into
every build. A part here is a subcircuit written on the native special-function
devices, and some are built from others. A deck names it with no include. Its
pin order and parameter names are what the schematic binds: change them only
together with the part's descriptor. The comment above a part, its name first
and then `Pins:` with the pins in order, is what the pages say of it.

Internal stages that carry no supply current of their own are referenced to the
global ground, so a part's supply pins carry its quiescent current and the
current its output delivers, and nothing else. An output's current is steered to
the positive supply pin while sourced and to the negative one while sunk by a
split that is smooth through zero (a 1 nA knee), which keeps Newton away from
the corner a hard `max()` would put there.

`spice/parts/` holds the named devices, one folder per part number:
`GROUP/NAME/` with the model in `NAME.lib` and the device's page in
`record.json`. A model is fitted to the data sheet the page names. A deck that
names a device and does not define it gets the model from here, and whatever the
deck defines under that name wins. A new folder also needs a line in the list in
`crates/rspice-core-base/src/builtin_lib/parts.rs`.

A diode, transistor or FET with no chosen model runs the standard SPICE
defaults. The repository carries no third-party SPICE model libraries.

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

No root-level BSIM4 Verilog-A source is bundled. The engine uses
[native BSIM4 v4.8](../crates/rspice-core-devices/src/device/mosfet/bsim4v8/)
for MOS `LEVEL=14/54`.

## Generated model checks and limitations

The [catalog tests](../tools/rspice-conformance/tests/veriloga_golden.rs)
compare results with saved values and check derivatives numerically.
Physical accuracy requires independent data for the specific model version.
The bundled ASM-HEMT and MVSG-CMC models lack that independent
qualification.

- The [HiSIM-SOTB 1.3.0 correction](veriloga/cmc/PROVENANCE.md) restores
  small-signal drain conductance at zero drain-source voltage without
  introducing a DC current offset.
- MEXTRAM 504/505 at `Ic1c2 = 0` and BSIM-SOI at source/drain reversal
  have different one-sided charge derivatives. The tests check both slopes
  and the branch selected at equality.
- The engine [rejects harmonic balance](../crates/rspice-core/src/engine/analysis_capability.rs)
  for [BSIM-SOI 4.6.1](veriloga/bsimsoi_4.6.1/PROVENANCE.md) (`bsimsoi_va`).
  In the common-source test, the floating body settled too slowly to verify
  the periodic solution against transient and shooting results.
- The [compiler test notes](../crates/rspice-veriloga/README.md#testing)
  identify a historical external BSIM4.8 file whose unnamed noise branches
  disconnect the internal drain and source.
