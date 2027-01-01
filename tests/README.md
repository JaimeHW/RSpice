# RSpice test circuits and references

Use the [conformance guide](../tools/rspice-conformance/README.md) for commands
and the [CI guide](../.github/CI.md) for when each suite runs. A passing test
may mean a numerical match, a completed run, or an expected diagnostic. Check
the case's contract before interpreting a result.

## Analog and process tests

| Inputs | What the suite checks |
| --- | --- |
| [ngspice](ngspice/README) | The [validation manifest](ngspice/validation-manifest.tsv) describes the checks on ngspice 46 circuits and reference outputs. |
| [Xyce](xyce/) | [Per-deck contracts](xyce/contract-manifest.tsv) distinguish executed, unsupported and excluded cases. [Transient alignment](xyce/grid-alignment-manifest.tsv) tracks results matched by step index. |
| [GF180MCU](gf180mcu/) | Foundry device curves against ngspice data, including process corners and temperature sweeps. See the [vendoring notes](gf180mcu/RSPICE-VENDORING.md). |
| [Process kits](process-kits/) | The [process kit tests](../tools/rspice-conformance/tests/process_kits.rs) use saved ngspice references for GF180MCU, SKY130 and IHP SG13G2. GF180MCU is bundled. The other kits download on first use. |
| [ISCAS85](iscas85/) and [paranoia](paranoia/) | The [execution suite](../tools/rspice-conformance/tests/execution_corpora.rs) runs transistor-level benchmarks and ngspice examples. The manifests distinguish numerical comparisons, execution checks and expected refusals. ISCAS85 simulations require `RSPICE_EXECUTION_EXTENDED=1`. |

## Digital, mixed-signal and application tests

- [Verilog](verilog/) pairs designs with stimuli and records the external
  Icarus test selections. The [digital suite](../tools/rspice-conformance/tests/verilog_oracles.rs)
  checks expected traces locally. Nightly qualification also requires live
  Icarus Verilog and Verilator comparisons.
- [Mixed-signal designs](mixed-corpus/) combine SPICE, XSPICE and Verilog-AMS.
  Each design declares analyses, tolerances and references. Its `outcomes.tsv`
  records the expected result for each variant, analysis and execution route.
  See the [reference provenance](mixed-corpus/RSPICE-VENDORING.md) and
  [strict checks](../tools/rspice-conformance/README.md#mixed-signal-checks).
- [Application fixtures](gui-reference/) include circuit decks, sweep data
  and SystemVerilog sources for [workbench tests](../crates/rspice-app/src/feature_tests/).

## Provenance and redistribution

The READMEs under [Xyce](xyce/README.md) describe the upstream test harness.
Keep each suite's manifests, references and notices with its inputs. When
updating upstream material, document the source revision, edits and exclusions.
The [paranoia vendoring notes](paranoia/RSPICE-VENDORING.md) identify
proprietary device models excluded from this checkout.

**ISCAS85 redistribution remains unresolved.** Read the
[ISCAS85 licensing notes](iscas85/RSPICE-VENDORING.md) before shipping the
`tests/` tree. See [NOTICE](../NOTICE) for third-party attributions.
