# Verilog-A follow-up gate

Run these commands from the checkout root with Python 3.10 or newer and the workspace Rust toolchain. The runner builds and executes host binaries. Use an x86-64 or AArch64 native JIT host and leave `CARGO_BUILD_TARGET` unset. The Wasmi tests execute emitted WebAssembly on that host. They run both the automatic plan and forced postfix plan for each key.

```sh
python3 tools/ci/veriloga_audit.py --followup inventory
python3 tools/ci/veriloga_audit.py --followup smoke
python3 tools/ci/veriloga_audit.py --followup full --followup-out target/followup-report
python3 tools/ci/veriloga_audit.py --dec16 target/followup-report/dec16-cli.tsv target/followup-report/dec16-vm.tsv target/followup-report/dec16-native.tsv
```

* Inventory verifies the 36 original cases, the original December 16 registrations, the 1,241 follow-up keys and the negative harness tests. The reference fingerprints cover the generator sources and every suite, route, name, task, measurement, analysis, unit and tolerance. Only change `reference.json` in a reviewed change to the fixtures or reference contract.
* Smoke also runs 17 native cases. It builds the existing core integration test binary if needed.
* Full builds debug workers under separate `target/followup-build` directories. Start with a clean checkout or an empty `CARGO_TARGET_DIR` for clean-build evidence. Each run starts with a fresh model cache per route. The second pass invokes Cargo again and reuses only that run's cache. All worker hashes and observed values must remain identical.
* Before tagging, run `python3 tools/ci/veriloga_audit.py --followup release` in a clean checkout. This optimizes the test binaries and the CLI. To qualify an already built CLI, add `--followup-cli path/to/rspice`. The `principal` mode checks just the 43 main cases with a release CLI. Both modes check the CLI's target, profile and commit.

The output directory must be new. Omit `--followup-out` to generate a unique path. Worker JSON records the revision, toolchain, command, build features, binary digest and cache state. Sample JSON records actual backends and data. Each key is `suite/route/name`, split at just the first two slashes. The runner checks the raw measurements against analytical references before producing the prior replay TSVs. AC vectors contain real then imaginary components at 1 Hz and 10 Hz. The dynamic suite reports DC followed by the complex 1 Hz response. Coupled and CLI current probes retain the load sign defined by each fixture. The matrix reference uses independent dense elimination in the core test target. There are no expected failures.
