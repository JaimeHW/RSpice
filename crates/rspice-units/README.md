# rspice-units

The simulator and [results layer](../rspice-results) use `MeasurementUnit` to
record the physical meaning of a number. Use `known` to check a symbol and
`convert_value` to convert between compatible units.

```rust
use rspice_units::MeasurementUnit;

let volts = MeasurementUnit::known("V").unwrap();
assert_eq!(volts.convert_value(0.25, "mV").unwrap(), 250.0);
assert!(volts.convert_value(0.25, "A").is_err());
```

## Choosing a unit

- Use `"1"` for a dimensionless ratio. A value of `0.5` converts to `50` in
  `"%"`. Use `MeasurementUnit::Unknown` when the producer cannot infer a unit.
  Conversions from `Unknown` and conversions with non-finite values fail.
- Use `same_scale_as` to check whether values can be compared directly.
  `MΩ` and `mΩ` have the same dimensions but differ by a factor of a billion.
- Use `interval()` before combining temperature differences with other
  quantities. An absolute `0 °C` converts to `273.15 K`, while a change of
  `1 °C` spans `1 K`. `product` and `power` return `Unknown` for offset units
  or results outside the supported range.

The [parser](src/parse.rs) accepts products, quotients, powers, parentheses
and square roots, including `V^2/Hz`, `nV/sqrt(Hz)` and `A/√Hz`. It treats
`dBc/Hz` as a distinct phase-noise unit. It rejects control characters,
symbols over 256 bytes and dimensions that require finer than half powers.

## Reading stored measurements

`MeasurementUnits` records `value`, `raw_value` before projection, and `axis`.
A known unit serializes as `{"kind":"known","symbol":"V"}` and an unknown one
as `{"kind":"unknown"}`. Older records may omit unit metadata entirely.
Call `validate()` after deserializing to check the symbols. Both types reject
extra fields.

For interactive input and display preferences, see
[the quantity module](../rspice-vocabulary/src/quantity.rs).

Run `cargo test --locked -p rspice-units` from the workspace root.

Licensed under the [RSpice License](../../LICENSE).
