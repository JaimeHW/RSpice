# rspice-bench

Use `run` for process timings, [paired](#paired-ab-timing) to compare two
RSpice builds, and [scaling.py](scaling.py) for workloads with analytical
checks on every CSV export. The [in-process benchmarks](#other-commands)
isolate solver, compiler and model costs.

Measurement reports and same-host timing baselines belong in ignored
`target/benchmarks/` or CI artifact storage. Keep machine timings, scoreboards and
dated run archives out of the repository.

The host-independent correctness baseline belongs to
[`rspice-core`'s qualification tests](../../crates/rspice-core/tests/testdata/qualification/README.md).
It records capabilities and operation counts.

## Build and run

Run these commands from the repository root. The shell examples assume
the default Cargo target directory. On Windows append `.exe` to executable
paths passed as arguments.

```sh
cargo build --locked --release -p rspice-cli -p rspice-bench
target/release/rspice-bench run
```

The default run times the [hand-written circuits](circuits/) and decks
generated under `target/benchmarks/decks/`. It writes
`target/benchmarks/scoreboard.json`. Use `--circuits <DIR>` to time just
the `*.cir` files directly in a directory.

The runner finds `rspice` beside the benchmark executable or under
`target/release/`. To override it or include another simulator, set these
variables to absolute executable paths. Each child runs in its deck's directory.

| Variable | Command on eligible simulation workloads |
| --- | --- |
| `RSPICE_BENCH_RSPICE` | `rspice run <deck> -q` by default |
| `RSPICE_BENCH_NGSPICE` | `ngspice -b -r <raw> <deck>` using the console executable |
| `RSPICE_BENCH_ESPICE` | `<exe> <deck>` |

The optional columns skip the `mixed` suite and non-simulation commands.
ngspice batch mode needs an output request, so its timing includes a rawfile
write even on workloads where RSpice writes no result file.

Use the same machine for both runs. Run the first command on the reference
build and the second after switching to the candidate.

```sh
target/release/rspice-bench run --out target/benchmarks/reference.json
target/release/rspice-bench run \
  --baseline target/benchmarks/reference.json \
  --out target/benchmarks/candidate.json \
  --max-regression-percent 10
```

The gate requires matching methodology, repeat count, and deck names, plus the
same OS/architecture and logical CPU count by default. Control CPU model and
power settings separately.
Use unchanged deck contents, matching release profiles, and an idle machine.
`--allow-host-mismatch` is for exploratory comparisons only.

Each deck gets one untimed warmup followed by five timed runs by default.
Wall-clock time includes process startup, parsing, solving, and output
formatting. Child output is discarded. Filesystem caches may already be
warm. Reports give minimum, median and mean times. Comparisons use the median.
A failed simulator run or baseline comparison produces a nonzero exit code.

Use `rspice-bench <command> --help` for all flags and defaults.

## CLI scaling

Use Python 3.10+ with a release CLI. The script needs only the standard
library and creates its decks and CSV files in a temporary directory.

```sh
python tools/rspice-bench/scaling.py target/release/rspice --small
python tools/rspice-bench/scaling.py path/to/baseline --compare target/release/rspice
```

The first command exercises the smallest size of each workload. The second
runs both executables in alternating order across all sizes. Each size gets
one warmup and five timed runs per executable. Use `--samples` for more runs
or repeat `--case` to select workloads. Each JSON line reports the CLI version,
size, wall-clock samples and median in milliseconds. Timing includes startup,
parsing, simulation and CSV export. The script checks every export outside
the timer and exits on the first discrepancy.

| Case | Size | Expected output |
| --- | --- | --- |
| `ac` | 8k to 32k parallel resistors | Half-voltage divider and source current |
| `noise` | Same divider | Thermal noise of 500 Ω at 300.15 K and twice that amplitude at the input |
| `dc_save` | 1 to 200 saved currents among 10k resistors | Ohm's law at all 21 voltages |
| `labels` | 10 to 1500 AC frequencies | Complex gain of 100 RC filters and total source current |
| `fanout` | 100 to 10k Verilog-AMS listeners | One volt per rising edge and matching load current through 33 ns |

## FFT and periodic noise

The optional `analysis` command times the public kernels on prepared inputs.
Build both revisions with the same toolchain, profile and benchmark sources.

```sh
cargo build --locked --release -p rspice-bench --features analysis
target/release/rspice-bench analysis --workload fft --samples 9
target/release/rspice-bench analysis --workload qpnoise --samples 9
cargo test --locked -p rspice-bench --features analysis fft_rejects_zero_and_unavailable
```

Each case checks one untimed result and prints one JSON line with median
microseconds per call, including result allocation and disposal. Compare
matching rows on an idle machine. To compare peak resident memory, run the
two workloads in separate processes under a memory profiler such as
`/usr/bin/time -v` on Linux. That peak includes setup and checks.

- `fft` reads one prepared 65,536-point spectrum with SNDR alone and with
  THD, SFDR, SNR and ENOB added. A harmonic and a spur give each metric a
  known value. The separate test checks single and batched failure results
  on zero spectra and incomplete history.
- `qpnoise` times inverse transforms, terminal reads shared with PNOISE,
  and diode shot-noise source construction on a two-tone grid. Rows vary
  nodes, devices and phase samples one at a time. Each injection and every
  phase sample must match the ideal diode law. Compare `total_dc` and
  `sideband_10` across revisions for the mean and real (1,0) Fourier
  coefficient of the summed source densities in A²/Hz. These are source
  coefficients before any output transfer or sideband folding.

## Named populations

`run --suite <name>` and `paired --suite <name>` select a workload set from
[src/population.rs](src/population.rs). The runner writes generated decks to
`target/benchmarks/decks/<suite>/`. Circuit corpora run in place under
`tests/` so relative model paths resolve.

| Suite | Workloads |
| --- | --- |
| `startup` | Spawn floor, `--version`, and `check`, `run -q` and `run -q -o x.raw` on a five-line deck |
| `flat` | `check` and `run -q` on a flat 40,002-element diode ladder |
| `neospice` | Generated dividers (op, dc sweep, noise), RC/RLC/PULSE transients, resistor meshes, diode ladders, RC and diode-RC grids (ac, tran, noise), and op+ac op-amp cases |
| `gf180` | One GF180MCU BSIM4 I-V deck |
| `iscas` | ISCAS85 c499 and c880 transistor-level transients (minute-scale) |
| `mixed` | Three mixed-signal corpus designs (op and ac) |
| `all` | Every suite above |

The op-amp cases load the transistor-level `opampal` from the
[Xyce corpus](../../tests/xyce/Netlists/MCNC_BJT_OPAMPAL/) during generation.

Both process benchmarks record the time to launch
`rspice-bench --spawn-floor` and exit immediately. Use `--filter <text>`
to select workload IDs by substring. An empty match is an error.
ISCAS workloads use `--heavy-repeats` (default 1) without a warm-up in `run`.
Record machine conditions with `--label <text>`. Linux and macOS reports
also include system load averages.

## Paired A/B timing

Save a reference executable before building the candidate. Supply absolute
paths for both. The default suite is `neospice`.

```sh
target/release/rspice-bench paired \
  --a "$PWD/target/benchmarks/rspice-main" --b "$PWD/target/release/rspice" \
  --suite neospice --label "idle box"
```

For simulation workloads, both executables first write rawfiles.
The [comparison](src/rawcmp.rs) checks plot structure and requires
byte-identical vector data by default. It ignores run metadata such as dates.
`--tolerance <rel>` allows a per-value relative difference with a floor
scaled to each signal's peak. Startup and check commands produce no vectors.

The runner alternates A and B, starting with `--warmups` untimed pairs
(default 1) then `--pairs` timed pairs (default 10). ISCAS uses no warm-up
pairs and `--heavy-pairs` timed pairs (default 3). Each workload reports
the median and range of B/A. A ratio below 1 means B was faster. The
overall figure is the geometric mean of qualifying medians.

Different outputs disqualify a workload. A nonzero exit or timeout
(`--timeout-secs`) marks it failed. Both outcomes exclude it from the
summary and cause a nonzero benchmark exit. Inspect
`target/benchmarks/paired.json` (or `--out`) for details. Try the same
executable for A and B first to estimate run-to-run variability.

## Other commands

| Command | Purpose |
| --- | --- |
| `klu` | Measure solver analyze/factor/refactor/solve, check numerical accuracy, and apply optional fill or cost budgets |
| `native-jit` | Compare native Verilog-A execution against bytecode, checking numerical results and relative speedups |
| `generated-rust` | Authenticate generated Rust files and report source sizes and workspace/state payload counts |
| `generated-stamp` | Measure generated-model evaluation and stamping with an opt-in model feature |

Run each command from the repository root.

```sh
cargo run --locked --release -p rspice-bench -- klu --out target/benchmarks/klu.json
cargo run --locked --release -p rspice-bench -- native-jit --out target/benchmarks/native-jit.json
cargo run --locked -p rspice-bench -- generated-rust --out target/benchmarks/generated-rust.json
cargo run --locked --release -p rspice-bench --features generated-stamp-subset -- \
  generated-stamp --out target/benchmarks/generated-stamp.json
```

`generated-stamp-subset` selects five models. `generated-stamp` selects the
complete corpus.

CI runs KLU numerical/fill/relative-cost checks, generated-source resource
checks, native-JIT comparisons, and generated-model measurements. Nightly CI
measures the complete generated-model corpus. Workflows own their thresholds
and upload retained reports as artifacts. Absolute timing budgets are optional
and should be chosen on controlled hardware. Different compact models do not
have a universal runtime ratio.

## Macro workloads

| Deck | Coverage |
| --- | --- |
| `divider_ac.cir` | Process startup, parsing, and AC sweep overhead |
| `diode_rectifier.cir` | Nonlinear transient and diode limiting |
| `ring51.cir` | MOS evaluation in a ring oscillator |
| `mos_array_4096.cir` | Large MOS evaluation/stamp workload |
| `rc_ladder_100.cir` | Small sparse linear transient |
| `rc_ladder_1000.cir` | Medium sparse stamp/solve workload |
| `rc_ladder_10000.cir` | Large sparse factor/solve workload |

The three RC ladders and MOS array are generated by `src/generate.rs` on every
default run. The other decks are hand-maintained in the common RSpice/ngspice
dialect. The core's `macro_benchmark_contract` tests build the same 1k/10k
ladders and check them and selected-current behavior independently of timing
runs.

Licensed under the [RSpice License](../../LICENSE).
