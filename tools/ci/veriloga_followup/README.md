# Verilog-A follow-up gate

From the repository root, check the registered cases with Python 3.10 or
newer. This step runs without building the simulator.

```sh
python3 tools/ci/veriloga_audit.py --followup inventory
```

The inventory checks the compiler's capability versions, 36 baseline cases,
the December 16 registrations, 1,241 follow-up keys and the harness's
negative tests. [reference.json](reference.json) pins the generators, keys,
measurements, units and tolerances. Update it only when those inputs change.

## Run simulations

Use the workspace Rust toolchain on an x86-64 or AArch64 host with native
JIT support. Leave `CARGO_BUILD_TARGET` unset. The Wasmi tests execute
WebAssembly on the host with both automatic and forced postfix plans.

| `--followup` mode | What runs |
| --- | --- |
| `smoke` | 17 native cases using the core integration test binary |
| `principal` | 43 main cases using a release CLI |
| `full` | All cases using debug builds of the CLI, VM, native JIT and Wasmi workers |
| `release` | All cases using optimized builds. Requires a clean checkout. |

```sh
python3 tools/ci/veriloga_audit.py --followup smoke
python3 tools/ci/veriloga_audit.py --followup full --followup-out target/followup-report
```

Choose a new output directory or omit `--followup-out` for a unique path.
For `principal` and `release`, supply an existing CLI with
`--followup-cli /path/to/rspice` or let Cargo build it. The CLI's target,
profile and commit must match the run.

## Read the results

`full` and `release` run twice. Each worker starts with a fresh model cache
and reuses it on the second pass. Worker hashes and observations must
match across passes. Check `*-workers.json` for build details and
`*-samples.json` for measured values. Keys use `suite/route/name`, where
the name itself may contain slashes.

Both modes validate the December 16 results. You can also recheck the
exported tables without rebuilding.

```sh
python3 tools/ci/veriloga_audit.py --dec16 \
  target/followup-report/dec16-cli.tsv \
  target/followup-report/dec16-vm.tsv \
  target/followup-report/dec16-native.tsv
```
