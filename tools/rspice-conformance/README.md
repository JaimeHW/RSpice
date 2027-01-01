# rspice-conformance

These suites exercise the public simulation APIs and the CLI. See the
[test circuits](../../tests/README.md) for provenance and the
[local fixtures](testdata/README.md) for numerical and CLI regression checks.
Shipping crates do not depend on this tool.

## Running

From the repository root, choose the suite you need. Use release builds
for circuit sweeps and large generated models. The shell examples assume
the default Cargo target directory.

```sh
cargo test --locked --release -p rspice-conformance --test ngspice_regression
cargo test --locked --release -p rspice-conformance --test xyce_regression
cargo test --locked --release -p rspice-conformance --test execution_corpora
cargo test --locked --release -p rspice-conformance --test verilog_oracles -- --nocapture
```

The [default features](Cargo.toml) enable `circuit-suites`, `verilog-digital`
and `mixed-corpus`. They include a subset of the generated compact models.
For the full catalog, see [Verilog-A fixture checks](testdata/README.md#verilog-a-stamp-fixtures).

## Reading the results

| Test target | What a pass covers |
| --- | --- |
| [ngspice_regression](tests/ngspice_regression.rs) | Checks against saved ngspice outputs or the [declared check](../../tests/ngspice/validation-manifest.tsv) for each case. |
| [xyce_regression](tests/xyce_regression.rs) | Per-deck comparisons, expected unsupported cases, upstream exclusions and [transient grid alignment](../../tests/xyce/grid-alignment-manifest.tsv). |
| [gf180mcu_devices](tests/gf180mcu_devices.rs) | GF180MCU device curves against saved ngspice results. |
| [process_kits](tests/process_kits.rs) | Corner sweeps and Monte Carlo checks on available process kits. Set `RSPICE_PROCESS_KITS_REQUIRED=1` to fail on missing inputs. |
| [execution_corpora](tests/execution_corpora.rs) | ISCAS85 and paranoia decks. Numerical checks apply where the manifest supplies a reference. Other cases may check only execution or a specific refusal. |
| [verilog_oracles](tests/verilog_oracles.rs) | Digital traces against independent expectations, with live comparisons when the reference tools are available. |
| [mixed_corpus](tests/mixed_corpus.rs) | Agreement with recorded outcomes for the selected execution route. Use [strict checks](#mixed-signal-checks) to require every declared comparison. |
| [veriloga_golden](tests/veriloga_golden.rs) | Generated-model stamp and derivative checks for the selected build. |

Routine `execution_corpora` runs defer `!extended` decks. This includes
all ISCAS85 simulations. Set `RSPICE_EXECUTION_EXTENDED=1` to run those
decks and adjust `RSPICE_EXECUTION_DECK_TIMEOUT_MS` for slower cases.

The ngspice and Xyce tests run decks in separate child processes with time
limits. For a controlled comparison of numerical algorithms on the same
Xyce decks, use the [solver policy trial](testdata/solver-policies/README.md).

## Mixed-signal checks

Build the interpreter runner and check the SystemVerilog transient case
from design C8. This example pins the exact set of quantity and reference
pairs for a single design, variant and analysis.

```sh
cargo build --locked --release -p rspice-conformance --bin rspice-mixed-corpus
target/release/rspice-mixed-corpus run --design C8 --variant sv --analysis tran \
  --expect-route interp --strict \
  --expect-quantity ovs:O6,codes:O6,xab:O7,sv_clock:O6,sv_biquad:O6,sv_codes:O6,sv_plateaus:O6
```

An ordinary `run` checks for changes from each design's `outcomes.tsv`,
including improvements. A recorded refusal can therefore pass a regression
check. `--strict` additionally requires a fresh simulation, matching build and
execution evidence, and a passing result for each declared quantity and
reference. For [negative controls](src/suites/mixed/runner/refusals.rs) the
runner verifies the expected refusal at the correct instance and stage,
including prerequisite analyses. A periodic noise request can fail in the
preceding steady-state solve or in the noise analysis itself.

- Select cases with `--design`, `--variant` and `--analysis`. Add `--extended`
  for the extended analyses. `--shard K/N` divides the selected designs
  across workers. Unknown or repeated designs and empty selections fail.
- Add `--features veriloga-native` to the build for the native JIT and use
  `--expect-route native`. For the browser worker, pass
  `--expect-route worker --worker crates/rspice-app/web` after building the image. The
  [nightly workflow](../../.github/workflows/nightly-qualification.yml) shows
  the required artifacts and how to run the worker in Node and Chrome.
- The [reference notes](../../tests/mixed-corpus/RSPICE-VENDORING.md)
  identify the saved simulator outputs. O3 cases also need Icarus for live
  replay. Set `RSPICE_MIXED_ORACLES_REQUIRED=1` to require it.
- The runner records its Git revision at build time. For source archives,
  set `RSPICE_GIT_REV` to the full 40-character source commit when building.
  An unknown revision cannot qualify a strict run.
- `--producer` accepts external results. Adding `--expect-route` checks
  metadata and observation shape. Replays, perturbation runs and `--record`
  cannot satisfy `--strict`.
- `run` and `capture` accept `--jobs N`, defaulting to available parallelism.
  O2 captures run serially. `run --record` updates the design's outcome
  table under a lock. Review the cause of any change before recording.
  `capture --update` rewrites references. Omit `--update` to verify them.
- `probe a`, `probe b`, `probe c` and `probe d` run individual boundary cases.

## Digital and SystemVerilog checks

`verilog_oracles` compares Icarus Verilog with Verilator on the two-state
corpus and compares RSpice with Icarus where both support a case. Without
the tools, local runs still check corpus integrity, generated testbenches
and RSpice traces against independently derived expectations. Use
`-- --nocapture` to see skipped comparisons. Nightly qualification sets
`RSPICE_VERILOG_ORACLES_REQUIRED=1` so missing tools fail the job.

For external SystemVerilog tests, point `RSPICE_IVTEST_DIR` at the `ivtest`
directory of an Icarus v13_0 checkout. Put that release's `iverilog` and
`vvp` on PATH or set `RSPICE_IVERILOG_EXE` and `RSPICE_VVP_EXE`.

```sh
cargo build --locked --release -p rspice-conformance --bin rspice-ivtest
target/release/rspice-ivtest select --sv
target/release/rspice-ivtest oracle --sv
target/release/rspice-ivtest run --sv --only br_gh1143a
```

`select --sv` lists candidates, exclusions and language flags. Only explicit
`-g2005-sv`, `-g2009` and `-g2012` cases with matching runtime options run.
`run --sv` requires a passing Icarus run with the original flags before
checking the same expectations under RSpice's 1800-2017 subset. Omit
`--only` to check all selected tests. Compile errors require a reviewed
diagnostic and location. This mode leaves the Verilog and AMS manifests
unchanged.

## Ordered control scripts

The [paranoia execution manifest](../../tests/paranoia/execution-manifest.tsv)
marks ordered scripts with `!control`. Each needs `<deck>.control.json` and
`<deck>.control.oracle.json`. The contract declares the source lines, datasets
and probes. The saved reference binds the expanded source, contract, ngspice
version and executable identity to the captured coordinates and values.
Missing, reordered, extra or incomplete runs fail the check.

The shared control interpreter handles assignments, loops, source changes,
analyses and presentation vectors. These headless checks exclude plot
rendering. A deck without `!control` may have only selected analyses covered.
The original BJT foreach and memristor examples use ordered execution.

Use [rspice-ngspice-oracle-capture](src/bin/ngspice_oracle_capture.rs) with
`--corpus paranoia --ngspice-exe <path> --case <relative-path>` to check
an individual reference. `--update` writes new references. The capture inserts
raw writes and occurrence markers after analysis commands. Version 1 uses
`CSNUMPREC=17` to avoid six-digit rounding of `$&variable` substitutions.
Earlier `.oracle.out` files remain separate. A control `run` requires a
single OP, AC or transient analysis. A transient may use `!measures` with
its gates file. Multiple-analysis `run` and repeated measure occurrences
are unsupported.

The original `various/ro_17_4.cir` starts at a metastable operating point
with no specified disturbance. Its 5 ns run checks execution, probes, final
time and finite output. Its historical startup thresholds are diagnostic
only (`oracle_compared=false`). The companion `ro_17_4_startup.cir` adds
`.ic v(18)=1` and runs for 30 ns with a maximum step of 20 ps. It compares
startup crossings within one maximum step and checks the settled period and
rail amplitude over 20–30 ns against a separate ngspice reference.

Licensed under the [RSpice License](../../LICENSE).
