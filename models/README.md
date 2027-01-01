# Device models

Use [SPICE parts](#spice) by name in a deck. For Verilog-A, a build can
include [generated compact models](#veriloga) or compile behavioral source
when a design uses it. See [device routing](../crates/rspice-core/README.md#device-routing)
for how the engine chooses a model from its name, type and `LEVEL`.

## `spice/`

- [`functional/`](spice/functional/) contains RSpice subcircuits grouped by
  function. Every build embeds these parts, so a deck can instantiate them
  with an `X` line without an `.INCLUDE`. The comment above each definition
  describes its behavior and pin order. Keep the `Pins:` comment, subcircuit
  terminals, parameter names and schematic descriptor in sync.
- [`parts/`](spice/parts/) holds named devices. Each `GROUP/NAME/` folder
  contains `NAME.lib` and a `record.json` with manufacturer, order codes,
  data sheet and ratings. The [built-in list](../crates/rspice-core-base/src/builtin_lib/parts.rs)
  embeds both files. A definition in the deck or an included file takes
  precedence over a bundled device with the same name.

For example, [the functional op-amp](spice/functional/amplifiers.lib)
takes its inputs, supply rails and output in that order.

```text
Xamp inp inn vp vn out RSPICE_FN_OPAMP GBW=10Meg
```

The output stage draws sourced current from the positive rail and returns
sunk current to the negative rail. The split has a 1 nA smoothing scale near
zero. Internal compensation nodes reference ground. Consult the individual
subcircuit before using supply current as a power estimate.

The [generic device cards](../crates/rspice-core-base/src/builtin_lib.rs)
use SPICE defaults for supported families, including ordinary junction
diodes, bipolar transistors and FETs. Assign a model explicitly for a
Zener diode, Schottky diode, LED or self-heating bipolar transistor.

## `veriloga/`

- [`constants.vams`](veriloga/constants.vams) and
  [`disciplines.vams`](veriloga/disciplines.vams) are standard support headers.
- [`behavioral/`](veriloga/behavioral/) contains RSpice modules compiled when
  a design uses them. The [behavioral tests](../crates/rspice-core/tests/veriloga/behavioral_library.rs)
  check their results against analytic expressions.
- [`cmc/`](veriloga/cmc/) contains redistributable Compact Model Coalition
  packages in their upstream layouts. See [provenance](veriloga/cmc/PROVENANCE.md),
  [NOTICE](../NOTICE) and each package's license and notice files. The
  package-specific terms govern their use. OMI packages are excluded.

The [generator](../crates/rspice-veriloga/README.md#generating-the-built-in-device-models)
discovers compact models in CMC and other Verilog-A packages. It scopes
includes to the package and skips directories with a `.rspice-veriloga-skip`
marker, including `behavioral/`. Each [catalog entry](../crates/rspice-veriloga-models/README.md#models)
has its own `veriloga-model-*` feature. MOS `LEVEL=14/54` uses
[native BSIM4 v4.8](../crates/rspice-core-devices/src/device/mosfet/bsim4v8/).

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
