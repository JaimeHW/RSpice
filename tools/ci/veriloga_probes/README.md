# Verilog-A dispatch and digital compilation probes

These are focused regression tests and exploratory timings. The measurements use
Windows x86-64, Rust 1.95, the debug profile without debug information, and
Chromium 151.0.7922.34. The comparison started from `305f1cde33`. Builds
on the same machine competed for resources. Use allocation counts, numerical
checks and build counts as the regression criteria. Timing samples include
instrumentation and do not predict release performance on full circuits.

## Compare compact models against OpenVAF-R

The optional `osdi.py` probe uses Python 3.10+, an RSpice CLI, an OpenVAF-R
executable with its linker available, and an ngspice console with OSDI
support. Use OpenVAF-Reloaded/OpenVAF integration sources at
`1b6858d4c04532ff3766d3191bdd0e6814e556ae`. Run from the RSpice root.

```sh
python3 tools/ci/veriloga_probes/osdi.py --rspice target/release/rspice \
  --openvaf /path/to/openvaf-r --ngspice /path/to/ngspice \
  --integration-tests /path/to/OpenVAF/integration_tests --adapt
```

Each model uses the same source and electrical bias in both simulators.
The test sweeps DC current and excites each driven terminal separately for
complex admittance and incremental capacitance. HICUM also drives a 100 ohm
load for input and output noise. VBIC uses the local four-terminal model
with explicit 1 ohm contact resistances and a 1 fA Newton tolerance in
both hosts. The probe rejects a transient operating point fallback in ngspice.
Use `--module bsimbulk --temp 27 --temp 85` for a temperature sweep. Each
invocation uses temporary files.

Omit `--adapt` to compare the unmodified inputs. Two known differences
on OpenVAF-R v24.0.3mob are visible in that run. In BSIM4, the unnamed
series branches receive a noise current after a short. RSpice reports
`VA-SEM-NOISE-REPLACES-POTENTIAL` and opens the branches in DC. In HiSIM2,
the compilers disagree on a subtraction in the full model's Fdd calculation.
The adapted comparison gives BSIM4 distinct noise branches and regroups
the HiSIM2 subtraction algebraically in temporary copies for both tools.
Both modes fail on any measurement outside tolerance.

## Native probes

```sh
cargo test -p rspice-veriloga --locked --features native,wasm-jit \
  --test digital_jit_compilation --test jit_stamp_allocations --lib -- \
  digital::cache parallel_digital_program_misses static_dae host_allocation_counts --nocapture
```

**EXP03.** A quadratic one-port device runs 16 warmups and 1,000 stamps per
measurement. A separate check enters another static probe in a stamp callback
and verifies both Jacobians. The library tests cover integrator, delay, filter
and event history, repeated probes and failure isolation.

| Native case | Rust allocator requests | Bytes requested | Median ms per 1,000 stamps |
| --- | ---: | ---: | ---: |
| Normal stamp | 0 | 0 | 2.66 |
| Static probe with isolated clone | 4,000 | 120,000 | 6.14 |
| Experimental static reuse | 0 | 0 | 7.60 |

The trial used a per-thread context, checked it out before cloning from the
device and reset it from a blank context on success. Failure dropped the
scratch. This kept files, model references and candidates out of idle storage.
The extra copies and reset cost more on this device than the four allocations
they saved. Five interleaved samples of the existing probe took 5.991, 5.878,
6.595, 6.320 and 6.145 ms. The corresponding trial samples took 7.940,
7.720, 7.601, 7.510 and 7.583 ms. The isolated clone stays in production.
The test budgets allow a future improvement without weakening the zero-call
check on the normal path.

**EXP04.** Four threads synchronize before compiling the same sealed digital
plan with 128 processes. All four results remain alive through the identity
check. Each round then releases the programs, making the next round cold.
The test times compilation and thread completion after the barrier opens.
It excludes building the canonical plan, spawning threads and simulation.

| Digital case | Different programs per round | Median µs by 15-round run |
| --- | ---: | --- |
| Previous weak-only cache | 4 | 4,587 / 4,187 / 3,922 / 3,863 / 3,881 |
| Coordinated misses | 1 | 3,616 / 3,699 / 3,747 / 3,623 / 3,714 |

The median of the five run medians changed from 3.922 to 3.699 ms. The
cache shares work by identity, with weak references after publication.
Separate unit tests count builds, exercise distinct keys and recursive
requests, and check release and retry after an error or unwind.

## Browser probe

Set `CARGO_TARGET_DIR` to a fresh directory. Install the Rust
`wasm32-unknown-unknown` target and put the `wasm-bindgen` CLI version that
matches `Cargo.lock` on PATH. These measurements used 0.2.130.

```sh
cargo build -p rspice-veriloga --lib --locked --features wasm-jit --target wasm32-unknown-unknown
python tools/ci/veriloga_probes/run_browser.py /path/to/chrome-headless-shell
```

The script links the probe against the built library, serves the generated
files on loopback and runs Chromium with synchronous WebAssembly compilation
enabled for the large debug binary. A minimal JS bridge counts generated
module calls and imports. This measures Rust heap requests during actual
primary Wasm dispatch into secondary modules. It excludes the GUI worker,
JavaScript heap and engine-internal allocations. The harness checks current
and Jacobian values, refuses nested dispatch, rejects a stamp after execution
and verifies subsequent replay. The derivative case first accepts 1 V, rejects
9 V during the next step, then checks the 1.5 V trial against accepted history.

**EXP03.** Each batch runs 1,000 warmed stamps and 1,000 dispatches.
The first two cases were timed in five batches per version. The derivative
case was added afterward as a history check.

| Model | Helper calls | Previous requests / bytes | New requests / bytes | Median ms before → after |
| --- | ---: | ---: | ---: | ---: |
| `V*V` | 0 | 7,000 / 240,000 | 0 / 0 | 18.9 → 12.4 |
| `sin(V)` | 2,000 | 7,000 / 240,000 | 0 / 0 | 15.1 → 12.0 |
| `ddt(V)` | 2,000 | unmeasured | 0 / 0 | unmeasured → 17.1 |

An independent component count in Chromium gave 5,000 requests for 148,000
bytes constructing empty contexts and 1,000 for 64,000 bytes constructing
eight-slot stacks. Owning a copy of the 28-byte export name accounted for
the remaining 1,000 requests. The revised dispatch borrows the export name
and reuses an empty context plus cleared stack capacity. The active device
retains its own state. The check fails on warmed Rust allocations.
