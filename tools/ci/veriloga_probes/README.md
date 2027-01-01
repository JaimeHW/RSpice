# Verilog-A dispatch and digital compilation probes

Run these checks from the repository root. Use the numerical comparisons,
allocation budgets and program counts to detect regressions. Elapsed times
include instrumentation and vary by host.

## Native probes

```sh
cargo test -p rspice-veriloga --locked --features native,wasm-jit \
  --test digital_jit_compilation --test jit_stamp_allocations --lib -- \
  digital::cache parallel_digital_program_misses static_dae host_allocation_counts --nocapture
```

- The [stamp allocation test](../../../crates/rspice-veriloga/tests/jit_stamp_allocations.rs)
  counts Rust allocation requests over 1,000 operations after 16 warmups.
  Normal stamps must make zero requests. Static probes may make up to
  4,000. A nested probe also checks that both Jacobians stay independent.
- The [digital compilation test](../../../crates/rspice-veriloga/tests/digital_jit_compilation.rs)
  starts four threads on the same uncached plan. All four must receive
  the same compiled program in each of 15 rounds.

## Browser probe

Use the `wasm32-unknown-unknown` target, a Chromium headless shell and
the `wasm-bindgen` CLI version in [Cargo.lock](../../../Cargo.lock).
Use a fresh `CARGO_TARGET_DIR` so the runner finds exactly one build of
each library. Run the build and the probe in the same Bash session.

```bash
mkdir -p target
export CARGO_TARGET_DIR="$(mktemp -d "$PWD/target/browser-probe.XXXXXX")"
cargo build -p rspice-veriloga --lib --locked --features wasm-jit --target wasm32-unknown-unknown
python3 tools/ci/veriloga_probes/run_browser.py /path/to/chrome-headless-shell
```

The [runner](run_browser.py) serves the probe on loopback and prints JSON.
Each batch checks 1,000 dispatches for `V*V`, `sin(V)` or `ddt(V)`.
A warmed batch must make zero Rust allocation requests. The probe also
checks currents, Jacobians, nested dispatch rejection and recovery after a
failed stamp. JavaScript and browser engine allocations are outside the count.

## Compare compact models against OpenVAF-R

The optional [OSDI comparison](osdi.py) needs Python 3.10 or newer, the
RSpice CLI, OpenVAF-R with a linker, and ngspice with OSDI support. Use
the `integration_tests` directory from OpenVAF-Reloaded/OpenVAF revision
`1b6858d4c04532ff3766d3191bdd0e6814e556ae`.

```sh
python3 tools/ci/veriloga_probes/osdi.py --rspice target/release/rspice \
  --openvaf /path/to/openvaf-r --ngspice /path/to/ngspice \
  --integration-tests /path/to/OpenVAF/integration_tests --adapt
```

The probe compares DC currents, incremental conductance and capacitance
at matching biases. HICUM also checks input and output noise with a 100 Ω
load. VBIC uses the local four-terminal model with 1 Ω contact resistances.
To select one module and two temperatures, add
`--module bsimbulk --temp 27 --temp 85`. The default temperature is 27 °C.

`--adapt` gives BSIM4 separate noise branches and regroups a HiSIM2
subtraction in temporary copies shared by both compilers. Omit it to test
the original sources. Either mode fails on out-of-tolerance measurements
or an ngspice fallback to a transient operating point.
