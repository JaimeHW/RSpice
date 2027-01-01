# Conformance fixtures

Run commands from the repository root. The [conformance guide](../README.md)
covers the shared circuit corpora under [tests/](../../../tests/).

## CLI and solver regressions

| Fixtures | Purpose |
| --- | --- |
| [Core engine](core-engine/replay.py) and [December 20 cases](core-engine-20261220/replay.py) | Replay CLI checks on a specified executable. |
| [December 25 cases](core-engine-20261225/README.md) | Check numerical results, expected diagnostics and scaling workloads. |
| [RF checks](rf/checks.tsv) | [Replay](rf/replay.py) RF and periodic analyses, including the documented loop-gain examples. |
| [Solver policies](solver-policies/README.md) | Compare numerical policy choices against fixed Xyce contracts. |

## Verilog-A stamp fixtures

[veriloga-golden/](veriloga-golden/) stores numerical snapshots for the
generated compact models. Use the same feature set as nightly verification.

```sh
cargo build --locked --release -p rspice-conformance --features veriloga-builtins --bin rspice-veriloga-golden
target/release/rspice-veriloga-golden verify
target/release/rspice-veriloga-golden audit
```

`verify` checks the fixture inventory and compares recomputed stamps with
the saved values. Use `--exact` for bit-identical replay. A snapshot can
preserve an existing error. `audit` independently estimates derivatives from
finite differences of currents and stored charges. It exits 1 for failures,
3 for unresolved significant derivatives alone and 0 when neither occurs.
The [catalog tests](../tests/veriloga_golden.rs) also cover one-sided slopes.

To prepare a new set for review, choose a destination that does not exist.

```sh
target/release/rspice-veriloga-golden capture --out target/veriloga-golden-candidate
```

By default, `capture` writes all compiled models together. Review the numerical
differences and derivative checks before updating the checked-in fixtures.
