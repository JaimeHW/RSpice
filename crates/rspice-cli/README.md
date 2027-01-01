# RSpice CLI

Use `rspice` to check a SPICE netlist, run simulations, measure waveforms
and compare results with a reference.

[Quick start](#quick-start) · [Commands](#commands) · [Output files](#output-files) ·
[Configuration](#configuration-file) · [Exit codes](#exit-codes) · [CI](#ci-integration)

## Quick start

If you need the `rspice` command, install it from the
[repository root](../../README.md#quick-start).

```bash
cargo install --locked --path crates/rspice-cli
```

Save this RC low-pass filter as `rc.sp`.

```spice
* RC low-pass step response
V1 in 0 PULSE(0 5 0 100n 100n 1m 2m)
R1 in out 1k
C1 out 0 100n
.TRAN 1u 1m
.MEAS TRAN vpeak MAX V(out) FROM=0 TO=1m
.MEAS TRAN risetime TRIG V(out) VAL=0.5 RISE=1 TARG V(out) VAL=4.5 RISE=1
.END
```

Check the circuit and save its waveforms as CSV.

```bash
rspice check rc.sp
rspice run rc.sp -o wave.csv -f csv
```

```console
✓ Transient complete: 1051 time points computed
  Measurement Results (TRAN, 2):
    VPEAK = 4.999773e+00
    RISETIME = 2.197207e-04
  Results exported to: wave.csv
```

Open `wave.csv` in a plotting tool. Keep `wave.rsr` to
[measure the waveform again](#working-with-saved-results-results) without rerunning the circuit.

<details>
<summary>Build locally or include the optional Verilog-A models</summary>

`cargo build --locked --release -p rspice-cli` creates `target/release/rspice`.
Add `--features generated-veriloga-catalog` to either Cargo command for
the [compact model catalog](../rspice-veriloga-models/README.md#models).
Use `rspice --version --verbose` to check the build and list its models.

</details>

## Commands

| Task | Commands |
| --- | --- |
| Prepare a circuit | [netlist](#exporting-a-native-project-netlist) · [info](#inspecting-a-netlist-info) · [check](#checking-a-deck-check) |
| Simulate | [run](#running-a-deck) · [campaign](#independent-deck-campaigns-campaign) · [study](#structured-studies-study) · [pz-study](#verilog-a-pole-zero-studies-pz-study) |
| Work with results | [results](#working-with-saved-results-results) · [convert](#converting-results-convert) · [compare](#comparing-results-compare) |
| Test HDL | [hdl run](#standalone-verilog-hdl-run) · [compile-va](#verilog-a-models-compile-va) |
| Inspect the installation | [health and capabilities](#health-and-capabilities) · [completions](#shell-completions) |

Use `rspice --help` to list commands. Add `--help` to any command to see
its options and defaults, for example `rspice run --help`.

<details>
<summary>All commands</summary>

<!-- CLI commands from Clap -->

| Command | Purpose |
| :--- | :--- |
| `run` | Run a SPICE simulation |
| `campaign` | Run independent decks from a versioned TOML manifest in isolated mode |
| `hdl` | Run standalone digital Verilog testbenches |
| `netlist` | Export the saved test of a native project as a runnable SPICE deck |
| `pz-study` | Study Verilog-A sampled filters in z or approximate transport delays in s |
| `health` | Probe backend liveness or numerical readiness |
| `capabilities` | Describe available CLI execution routes and result representations |
| `study` | Prepare and execute a versioned study over named analysis tasks |
| `info` | Display netlist information without simulating |
| `compile-va` | Check a Verilog-A, Verilog-AMS or supported digital module |
| `check` | Validate netlist syntax and connectivity |
| `convert` | Convert between output formats |
| `compare` | Compare results against golden file (regression testing) |
| `results` | Inspect saved evidence, measure a stored transient or export derived waveforms |
| `completions` | Generate shell completions on stdout |

<!-- end CLI commands -->

</details>

### Global options

| Option | Effect |
| --- | --- |
| `-q`, `--quiet` | Hide progress and routine logs. Requested data, script output, HDL text and errors remain visible. |
| `-v`, `--verbose` | Show more detail and enable debug logs unless `--log-level` overrides them. |
| `--config FILE` | Load a [TOML file](#configuration-file) in place of the user and project files. |
| `--isolated` | Ignore implicit settings, environment overrides and search paths. Explicit inputs, `-I` and `--config` still apply. |
| `--shipped-limits` | Use fixed resource limits instead of sizing them for the host. Individual overrides still apply. |
| `--log-level LEVEL` | `off`, `error`, `warn`, `info`, `debug` or `trace` |
| `--log-format FORMAT` | Write `text` or `json` logs to stderr. |
| `--error-format json` | Write diagnostics and logs as one JSON object per line on stderr. |

### Netlist options

`run`, `check`, `info` and `pz-study` share these options.

| Option | Effect |
| --- | --- |
| `-I DIR`, `--include DIR` | Add a search directory for includes and libraries. Repeat for multiple directories. |
| `-D NAME=VALUE`, `--define NAME=VALUE` | Set a root parameter before evaluating expressions and conditionals. Supply each name once. |
| `--spice-dialect DIALECT` | Select the root file's syntax and model conventions. Included files can declare a different dialect. |
| `--redefined-params MODE` | Resolve duplicate `.PARAM` definitions in one scope. |

`rspice` is the native input profile. It also accepts the names `best` and
`best_available`. The `ngspice` and `xyce` profiles change expressions,
source defaults, measurements and model selection. Support for `ltspice`
and `qspice` is partial. On `run`, `--solver-policy` selects numerical
behavior independently of the input profile.

Use `usefirst` or `uselast` to resolve duplicate parameters silently,
`usefirstwarn` or `uselastwarn` to warn, or `error` to reject them.
`ignore` means `usefirst` and `warning` means `usefirstwarn`.

A sweep overrides the parameters it varies at each point. Other `-D`
values remain in effect. Subcircuit parameters keep their local scope.
SPICE suffixes work in values such as `-D RLOAD=4.7k` and `--max-step 1u`.

### Shell completions

Generate a completion script for `bash`, `zsh`, `fish`, `powershell` or
`elvish`. For example, enable completions in the current Bash session.

```bash
source <(rspice completions bash)
```

## Checking a deck (`check`)

```bash
rspice check rc.sp --connectivity --models --strict
```

`check` validates the circuit, output probes and analysis requests across
variants and sweep points without solving. A loop of ideal voltage sources
or inductors is an error. Unsupported requests can produce warnings.
Script arguments that depend on runtime values cannot be fully checked.

| Option | What to look for |
| --- | --- |
| `--connectivity` | Floating nodes, isolated circuits and nodes with just one device terminal |
| `--models` | Undefined model references |
| `--converters` | Converters inserted at analog, digital and real-valued boundaries |
| `--strict` | Treat warnings as failures (exit 2) |
| `--json` | Read `valid`, `strict_valid` and `warnings` separately |
| `--timings FILE` | Collect [phase timings](#phase-timings) |

## Inspecting a netlist (`info`)

```bash
rspice info rc.sp --models --json
```

`info` lists elements, analyses, measurements and parser diagnostics before
expanding instances. Add `--detailed` for device connections, `--hierarchy`
for subcircuit definitions and calls, `--models` for model cards or `--params`
for root parameters. In JSON, `params` lists real values. Use
`parameter_definitions` for expressions and other types.

## Exporting a native project (`netlist`)

```bash
rspice netlist amplifier.rspiceproj -o top.cir
rspice run top.cir
```

`netlist` exports one saved test point without changing the project or
running a simulation. Use `--top LIB/CELL/VIEW` to select a saved schematic
consistent with the active configuration. Project include paths precede
additional `-I` directories.

Keep `top.cir` with its `top.cir.sources/` directory when present. The
default `top.cir.json` records dependencies, bindings and line origins.
Change its path with `--summary FILE` or send it to stdout with `--summary -`.

Save pending edits and embed HDL sources before exporting. The test must
have independent analyses and self-contained stimuli. Export excludes
run-set sweeps, FFT, data-driven AC, dependent tasks, external stimulus
tables, saved bias loads and retained measurement references. Acceptance
policies and history stay in the project.

## Running a deck

```bash
rspice run rc.sp --save "V(out)" -o out.csv -f csv --meas-file measurements.json
```

Use `--temp -40` to set the temperature in °C, `--progress` to display
transient progress and `--timeout 60` to limit wall time. A timeout exits
124. Supply `-` as the deck path to read from stdin.

### Analysis cards

Without a `.control` block, RSpice runs analysis cards in netlist order
and then processes transient spectra. A deck without an analysis card
gets a DC operating point. See the [analysis table](../../README.md#analyses)
for every card and the required order for periodic analyses.

| Task | How to specify it |
| --- | --- |
| Sweep a list of AC frequencies | Use `DATA=` on `.AC` with a single frequency column. |
| Evaluate noise at selected frequencies | Use `DATA=` on `.NOISE`. |
| Choose a periodic operating point | Put the carrier before the dependent card. Where supported, `FROM=` selects the carrier family. |
| Linearize at a transient state | Use `ACTIMES=` or `CHECKPOINT=` on a supported small-signal card. |
| Measure harmonics | `.FOUR` uses the preceding transient, or the first if none precedes it. |
| Compute an FFT | `.FFT` uses the first transient. |

### Control scripts

When the deck or an included file contains `.control`, the script controls
execution. Use `run` inside the block for supported deck analyses, or
request `op`, `dc`, `ac`, `noise`, `tran`, `tf`, `pz`, `sens`, `disto`, `stb`
or `dcmatch` directly. Check `rspice capabilities --json` for script support.

Scripts can change values with `alter`, set options, define variables with
`let` and use conditionals and loops. Analyses create numbered datasets
such as `ac1`. Use `abs(ac1.v(out))` to read a previous result. Each
`.STEP` or `.TEMP` point runs the script independently.

`print` writes samples even in quiet mode. With `--summary -`, look for a
companion `*.control-NNN.json` in the summary's `outputs`. `plot` saves an
SVG and a JSON file beside the output or deck. Select a real expression
for each trace. [File redirects](#files-requested-by-the-netlist) require
an explicit output directory.

### Solver options

| Option | Effect |
| --- | --- |
| `--solver-policy` | `rspice` (default), `ngspice` or `xyce` |
| `--convergence` | DC preset of `fast`, `default` or `robust` |
| `--maxiter`, `--gmin` | Newton iteration limit and initial convergence conductance |
| `--integration-method` | `trap` (default), `gear`, `euler` or `trapgear`, which switches to Gear-2 on ringing |
| `--min-step`, `--max-step` | Transient timestep bounds |
| `--trtol` | Transient truncation error tolerance |
| `--reltol` | Relative tolerance, including unspecified transient error and Newton tolerances |
| `--residual-reltol` | Relative tolerance for equation residuals |
| `--abstol` | Branch current absolute tolerance in amperes. `--current-abstol` takes precedence. |
| `--voltage-abstol` | Voltage absolute tolerance in volts |
| `--charge-abstol` | Charge absolute tolerance in coulombs |
| `--event-flux-abstol` | Flux-linkage tolerance at physical events, in weber-turns |

### Measurements and the exit status

Add `GOAL` and `TOL` to a `.MEAS` statement to turn an observation into a
pass/fail check. For example, replace the `vpeak` line in `rc.sp` with

```spice
.MEAS TRAN vpeak MAX V(out) FROM=0 TO=1m GOAL=5 TOL=0.01
```

With no explicit `TOL`, the tolerance is the larger of 1% of the absolute
goal and `1e-12`. Use `--meas-file FILE` for JSON or add `--meas-format csv`.
Read `classification` to distinguish `measured`, `verified` and `failed`.

A failed measurement normally exits 3. `--allow-failed-meas` can waive a
missed goal or trigger when the analysis ran. Missing analyses, missing checks,
assertion failures, HDL errors and failed energy checksums still fail.
`--allow-nonfinite` permits NaN or infinity where the output format allows it.
It leaves solver errors and measurement checks in force.

<details>
<summary>Measurement signals and continuous checks</summary>

| Analysis | Available quantities |
| --- | --- |
| TRAN | Node voltages, branch currents and `TIME` |
| DC | Signals along the sweep and the swept value |
| AC | Magnitude, dB, phase in degrees, real and imaginary parts of voltage or current, and frequency |
| NOISE | `ONOISE` and `INOISE` spectral densities |

Under `--spice-dialect xyce`, continuous measurements support `FAILVALUE`.
A record fails when its absolute value reaches the threshold. A stream
needs at least one record and every record must pass. JUnit and TAP
report each record separately.

</details>

### Analyses requested on the command line

These modes replace the deck's analysis requests. Choose one per invocation
without `.STEP` or `.TEMP`. Put dependent periodic analyses and their carriers
together in the netlist.

| Mode | Analysis | Options |
| --- | --- | --- |
| `--pss-freq F` | Periodic steady state | `--pss-harmonics N` (default 9), `--pss-tstab TIME` |
| `--hb-freq F` | Harmonic balance | `--hb-harmonics N` (default 9) |
| `--pz-input NODE --pz-output NODE` | Pole-zero | `--pz-transfer voltage` or `current` |
| `--sens-output NODE --sens-param NAME` | DC sensitivity to a parameter | `--sens-value VALUE` overrides the nominal value |
| `--sparam "P1+,P1-,P2+,P2-"` | Two-port S-parameters on the first `.AC` sweep | `--sparam-z0 OHMS` (default 50) |
| `--monte-carlo N` | N trials | [Sampling and continuation](#monte-carlo) |

### Process corners

```bash
rspice run amp.cir --corners tt,ss,ff --corner-lib devices.lib -j 3 -o out.csv -f csv
```

Each corner loads the matching library section and runs the deck's analyses.
Expect `out.tt.csv`, `out.ss.csv` and `out.ff.csv` for a single analysis.
Without `--corner-lib` all corners use the nominal models and RSpice warns
with `NOMINAL_CORNERS`. Corner names must be unique ignoring case. Use
corners separately from command-line analysis modes and `.STEP` or `.TEMP`.

### Sweeps and parallel runs

`.ALTER` and textual `.DATA` variants run independently. Use `-j N` or
`--jobs N` for variants and corners. The default is one worker. Zero uses
available cores up to `max_parallel_workers`. A failure in one variant
leaves the others running. The exit status covers the entire plan.

`.STEP` and `.TEMP` repeat the requested analyses at each point. Use
`--temp` only when the deck has no temperature axis. The `max_batch_runs`
limit counts variants, corners and sweep points. See [output naming](#artifact-naming)
to find each result.

### Monte Carlo

`.MC` and `--monte-carlo` resample the variations used by the circuit,
including statistical expressions, `DEV`, `LOT` and `.TOLERANCE`. Without
a spread, the default varies `.PARAM` values with a 1% Gaussian distribution.
Use `--seed N` to repeat the draw sequence or override an authored seed.

| Option | Effect |
| --- | --- |
| `--mc-param NAME` | Select a parameter to vary. Repeat for more parameters. |
| `--mc-distribution` | `gaussian`, `uniform` or `worst-case` |
| `--mc-spread` | Relative standard deviation for Gaussian sampling or relative tolerance otherwise |
| `--mc-start I` | Start at zero-based trial I, equivalent to `START` on an authored `.MC` card |

A parameter with its own spread keeps it. Extra parameter variation applies
alongside the circuit's other spreads. Statistics exclude nonconverging
trials. Check the failure count even when the command succeeds.

<details>
<summary>Split, resume or merge a Monte Carlo run</summary>

Use a single DC deck with parameter variation, no other analysis beyond
an optional `.OP` and no measurements or assertions. Select node voltages
with `--save`. The following batches cover indices 0–39 and 40–99.

```bash
rspice --isolated run amp.cir --monte-carlo 40 --seed 7 --save "V(out)" --mc-checkpoint a.bin
rspice --isolated run amp.cir --monte-carlo 60 --mc-start 40 --seed 7 --save "V(out)" --mc-checkpoint b.bin
rspice --isolated run amp.cir --monte-carlo 100 --seed 7 --save "V(out)" \
  --mc-checkpoint all.bin --mc-resume a.bin --mc-resume b.bin --mc-merge-only \
  -o population.json -f json --summary progress.json
```

Keep the build, inputs, configuration, seed, sampling law and ordered probe
list fixed. Checkpoint ranges must be disjoint. `--mc-merge-only` requires
complete coverage. Omit it to run missing trials. Check `--dry-run` before
a large merge. The final trial index must be below `max_batch_runs`.

</details>

## Output files

Use `-o FILE` (`--output`) for the destination and `-f FORMAT` (`--format`)
for the file type. The default comes from `output.format` and falls back
to `raw` even if the filename ends in `.csv`. Relative paths use
`output.output_directory` when set.

| Format | Use it for |
| --- | --- |
| `csv`, `tsv` | Tables for plotting and spreadsheets. Complex signals use separate real and imaginary columns. |
| `raw`, `ascii` | Binary or text SPICE rawfiles |
| `json` | Analysis results with signal descriptions, units, axes and analysis-specific data |
| `hdf5` | Structured numeric results with named sections |
| `vcd` | Digital and real-valued event traces. Use `--expand-buses` for one-bit variables. |

Use `--save` once per signal. It replaces the deck's `.SAVE`, `.PROBE`,
`.PRINT` and `.PLOT` selections. The analysis determines which formats can
represent its results. Use `--summary FILE` to find the files actually written.

### Artifact naming

For one analysis without a sweep, RSpice uses the requested filename.
Multiple analyses get separate files such as `out.tran-001.csv` and
`out.ac-001.csv`. Repeated analyses get increasing numbers. Variants,
corners and sweep coordinates add their own labels.

For a sweep that produces separate files, `*.run_set.json` lists the
results and `*.step_schema.json` describes the signals available at each
point. A missing signal has no value. Some uniform sweeps produce one
combined table.

### Streams and storage

```bash
rspice run - -o - -f csv < rc.sp > wave.csv
rspice run rc.sp --summary -
```

The first command reads a deck from stdin and prints one CSV table.
Includes resolve from the working directory. Only a single CSV or TSV
table can use `-o -`. Use `./-` for a literal filename. The second command
reserves stdout for one JSON summary. Choose one stdout destination per run.
Check the exit code even when the output looks complete.

A transient with a named waveform output normally keeps a sibling `.rsr`
directory. Without a file output the CLI uses temporary storage. `--no-store`
discards the working store after export but still needs disk space.
If storage fills, check `error.path` in the JSON diagnostic for a partial
store. You can inspect or recover readable samples with `results inspect`
or `convert`. Only a verified, complete store supports new measurements.

### Files requested by the netlist

For `.control` redirects, `.WAVE` and `.SAVEBIAS`, pass `--deck-output-dir results`.
Create the directory and its subdirectories first. Output paths in the
netlist must be relative to it. `--replace-deck-files` permits replacement
or append operations. `.LOADBIAS` reads relative to the deck.

To write Xyce tables, measurements and step files, use
`rspice run deck.cir --spice-dialect xyce --xyce-output-dir results`.
Use a fresh, existing directory. RSpice skips existing files with a warning.
Choose either `--xyce-output-dir` or `-o FILE`.

### Checkpoints and compression

```bash
rspice run rc.sp --tran-stop 500u --checkpoint state.chk -o trace.csv -f csv
rspice run rc.sp --resume state.chk -o trace.csv -f csv
```

Keep the deck byte-for-byte identical and use the same build, models and
settings. A compatible retained store lets the resumed run append to the
same output. With `--no-store` or `-o -`, new output begins at the checkpoint.
Forcing a step at the stop time can change the subsequent time grid.
All participating event models must support restart.

`--compress` reduces the exported waveform. Set the error tolerance with
`--compress-tol` (default `1e-4`). Measurements, Fourier analysis and FFT
use the original samples.

<details>
<summary>Harmonic balance, spectra and special columns</summary>

Harmonic balance exports one-sided peak phasors by default. Use
`--hb-two-sided` for positive and negative frequency bins. Each non-DC
component splits equally between the conjugate bins. Xyce output uses
two-sided bins.

`.FOUR` creates a result for each operand. `.FFT` records a status for
each request. An `incomplete-history` result gives the available range
without bins. Keep the complete transform for comparison.

| Column | Meaning |
| :--- | :--- |
| `<name>:unavailable(<reason>)` | `1` beside a missing scalar whose absence is proven: `positive_infinity`, `negative_infinity`, `no_crossover` or `empty_domain` |
| `<name>:sensitivity_status` | Per sample: `0` available, `1` zero output, `2` nondifferentiable magnitude, `3` outside the representable range |
| `<name>:monte_carlo_status` | A missing statistic: `1` empty population, `2` insufficient samples, `3` unrepresentable result |
| `mc:identity:…` | Exact text, integer and unit identities of a Monte Carlo report, text hex-encoded as UTF-8 |
| `stb:pole(N)`, `stb:completed(…)`, `stb:circuit_stability(…)`, `stb:circuit_poles(…)` | STB natural poles in rad/s, and the completion, stability and pole-spectrum verdicts |
| `pz:…` | Qualification of a pole-zero root set |

For CSV and TSV, preserve any trailing `# RSpiceTableLayoutV1` or
`# RSpiceTableLayoutV2` record. It describes a layout the column names
alone cannot express.

</details>

## Working with saved results (`results`)

Reuse `wave.rsr` from the [quick start](#quick-start) to find the peak
voltage and export the voltage drop across the resistor.

```bash
rspice results inspect wave.rsr --json
rspice results measure wave.rsr --meas "peak MAX V(out)" --json
rspice results derive wave.rsr --expression "V(in)-V(out)" -o drop.csv
```

- `inspect` lists signals, units, axis ranges and sections. Check
  `remeasurable` before requesting new measurements.
- `measure` takes the part after `.MEAS TRAN`. Repeat `--meas` for more
  checks. A failed goal or missing crossing exits 3.
- `derive` accepts one or more real expressions over saved signals and
  numeric literals. Write `.csv`, `.tsv` or `.json` outside the store.

All three accept `--json`. Only `inspect` works on ordinary exported
tables and partial stores. A discarded probe cannot be reconstructed.

## Converting results (`convert`)

```bash
rspice convert wave.rsr out.csv --to csv --variables "V(out)"
```

`--to` selects an [output format](#output-files). `--from` overrides
input detection. Touchstone and `.rsr` are additional input formats.
Use a different destination from the source.

| Option | Selection |
| --- | --- |
| `--variables NAME` | Repeat to select signals. Use `V(clk)` or `D(clk)` for ambiguous names. |
| `--start VALUE`, `--stop VALUE` | Clip the time or frequency axis. Use seconds for VCD. |
| `--section NAME_OR_INDEX` | Exact section name or one-based index for RAW, HDF5 or Touchstone. For a study, use the task ID. |
| `--expand-buses` | Split vectors when writing VCD. |
| `--fft-subset` | Export selected FFT requests or bin centers to partial JSON for inspection. |

Select a section when the input contains several. VCD-to-VCD conversion
preserves the integer timeline. In a sampled table, X and Z both become
0.5 and only the final value at each tick survives. Keep the VCD for
event comparisons.

## Comparing results (`compare`)

```bash
rspice compare wave.csv golden.csv --abstol 1e-9 --reltol 1e-6 --json
```

Put the new result first and the reference second. By default, every
golden section and signal must be present. A mismatch exits 3.

- A sample passes if its absolute **or** relative error is within tolerance.
  The defaults are `1e-9` absolute and `1e-6` relative. At a reference
  value of zero, only the absolute tolerance applies.
- Time, frequency and sweep coordinates use relative tolerance alone.
  A zero coordinate must match exactly. Units must agree.
- Native VCD comparisons distinguish 0, 1, X and Z and preserve the order
  of changes to each signal within a tick. `--lossy-table` explicitly
  accepts the loss of those distinctions for sampled comparison.

| Option | Effect |
| --- | --- |
| `--section`, `--variables` | Limit coverage to a section or selected signals. Inspect `sections` and `coverage` in JSON. |
| `--interpolate` | Resample onto the reference grid without extrapolation. |
| `--allow-truncated` | Compare only the overlap when row counts differ. |
| `--ignore-missing` | Waive missing reference signals. At least one dependent signal must match. |
| `--fail-fast` | Stop at the first difference. |
| `--policy FILE` | Apply per-signal numeric limits. |
| `--report-format junit --report-file FILE` | Save a JUnit report. |

**Golden updates.** `--bless` creates or replaces the reference. Review
the difference before using it and keep approval out of the CI comparison
step. Approval excludes `--section`, `--policy`, `--lossy-table` and JUnit.

### Per-signal comparison in CI

For two CSV files, save this as `limits.toml` to check the output voltage
over the first millisecond. Other signals keep the global tolerances.

```toml
schema_version = 1

[[signal]]
name = "V(out)"
abstol = 1e-4
reltol = 0.001
start = 0.0
stop = 0.001
```

```bash
rspice compare wave.csv golden.csv --policy limits.toml --report-format junit --report-file checks.xml
```

Each rule needs a matching signal. For a named section, use the exact
reference label from `sections.details`. Native VCD and typed FFT
comparisons accept JUnit reports but exclude numeric policies.

## Independent deck campaigns (`campaign`)

Use a campaign to run independent netlists. For example, save this as
`suite.toml` beside `rc.sp` and a second circuit called `amp.cir`.

```toml
schema_version = 1

[[jobs]]
id = "filter"
deck = "rc.sp"

[[jobs]]
id = "amplifier"
deck = "amp.cir"
```

```bash
rspice campaign suite.toml -j 2 -o first
rspice campaign suite.toml -j 2 -o second --retry first/campaign.json
```

Paths start beside the manifest. Job IDs must be unique ignoring case.
Optional `defines` and `includes` lists work like `-D` and `-I`. Set `seed`
only for Monte Carlo jobs. Campaigns always use isolated settings and
accept an explicit `--config`. Use individual `run` commands for control
scripts, external HDL, restarts or deck-directed writes.

Choose a new directory with `-o` (`--out-dir`) for each invocation. It contains
`campaign.json`, `junit.xml` and per-job results. Independent jobs continue
after a failure. If several jobs fail, the first in manifest order
determines the campaign's exit code.

`--retry` reuses verified successes from the same manifest path and job IDs.
Keep earlier result directories in place. Changed inputs or settings
trigger new runs. Missing or altered evidence fails verification.

## Structured studies (`study`)

Use a study when several analyses share a circuit or depend on each other.
The study supplies the analyses. Leave analysis cards and `.control` blocks
out of the circuit file.

Save this divider as `divider.cir`.

```spice
* Voltage divider
.param RLOAD=1k
V1 in 0 DC 1 AC 1
R1 in out 1k
R2 out 0 {RLOAD}
.end
```

Save the following as `study.json` in the same directory. The AC sweep
runs after the DC operating point.

```json
{
  "schema_version": 3,
  "id": "54dac9d3-e7c4-46d3-b2ae-9db058426b19",
  "circuit": { "path": "divider.cir" },
  "tasks": [
    { "id": "bias", "analysis": "DcOp" },
    {
      "id": "response",
      "depends_on": ["bias"],
      "analysis": {
        "Ac": {
          "start_freq": 1.0,
          "stop_freq": 1000000.0,
          "points_per_unit": 20,
          "sweep": "Decade"
        }
      }
    }
  ]
}
```

```bash
rspice study check study.json
rspice study plan study.json --json
rspice study run study.json -o retained.json
```

`check` validates inputs and dependencies. `plan` adds task order,
identities and source digests. All three commands accept `--json` and
`--timeout SECONDS`. Add `--progress-json` to `study run` for progress
events on stderr.

- Keep the study UUID and case-sensitive task IDs stable. `depends_on`
  lists prerequisites. Independent tasks can continue after a failure.
- `circuit.path` is relative to the study. Include directories and
  Verilog-A sources are relative to the circuit.
- Version 2 supports task graphs. Version 3 adds one top-level axis and
  explicit model bindings. Use `rspice capabilities --json` to see the
  supported task and export types, including restrictions on optimization
  and harmonic balance noise.
- A failed verification exits 3 and can leave a usable waveform. Read the
  task verdict before accepting a result. Skipped tasks have no waveform.

<details>
<summary>Add a sweep, corner, Monte Carlo axis or Verilog-A binding</summary>

Use one of these objects as the value of `axis` in a version 3 study.

```json
{"kind":"sweep","parameter":"RLOAD","values":[900,1000,1100]}
```

```json
{"kind":"corner","library":"devices.lib","sections":["slow","fast"]}
```

```json
{"kind":"monte_carlo","start":0,"trials":10,"seed":42,"parameters":["RLOAD"],"distribution":"uniform","spread":0.05}
```

For corners, provide the named sections in `devices.lib`. A Monte Carlo
axis needs finite, nonzero global parameters. `spread` means relative
standard deviation for `gaussian` and relative tolerance for `uniform`
or `worst_case`. Inspect `points[].coordinate` in the plan.

With an axis, `-o` writes an index. Keep the individual point files beside
it. To export a task, open its point file.

For a circuit that instantiates `Xload out 0 sink`, the following
`circuit` object binds `sink` to the `Load` module in `load.va`.

```json
{
  "path": "divider.cir",
  "models": [{"path": "load.va", "module": "Load", "alias": "sink"}]
}
```

Supply the source file. The JSON interface from `compile-va` cannot
replace it. Module names are case-sensitive. Aliases must be unique
under SPICE case folding.

</details>

### Exporting a saved study task

```bash
rspice results inspect retained.json --json
rspice convert retained.json gain.csv --section response --variables "V(out)" --to csv
```

For a multi-task result, `--section` takes the exact task ID. The original
circuit and model files can be offline.

## Verilog-A pole-zero studies (`pz-study`)

Use `rspice run` for an ordinary continuous-time `.PZ` analysis.
`pz-study` handles sampled filters and approximate transport delays.
Supply a deck with one `.PZ` card and a fresh operating point.

```sh
rspice pz-study sampled.cir --method sampled --max-hz 400 --json
rspice pz-study delayed.cir --method delay-pade --max-hz 50 --max-operator-error 0.003
```

- `sampled` returns z-plane roots. Filters need a shared sample period
  and first sample time. Keep `--max-hz` below Nyquist.
- `delay-pade` approximates each transport delay with a first-order Padé
  model. `--max-operator-error` bounds the error of each delay operator.
  Feedback can amplify that error in the circuit response.

`--json` writes `rspice.pz-study.v1` with complex roots as real and
imaginary pairs. These modes exclude `.control`, `ACTIMES` and `CHECKPOINT`.

## Standalone Verilog (`hdl run`)

Save this testbench as `clock.v`.

```verilog
`timescale 1ns/1ps
module tb;
  reg clk;
  initial begin
    clk = 0;
    repeat (8) #5 clk = ~clk;
    $finish;
  end
endmodule
```

```bash
rspice hdl run --top tb clock.v --vcd clock.vcd --summary clock.json
```

Use `--top` to choose the root module. Pass source files in compilation
order or supply `-f LIST` (`--file-list`). Each entry is a source path or a
nested `-f LIST` relative to that list. `--systemverilog` enables the supported
SystemVerilog subset for `.v` files. Use `-I` (`--include-dir`) for header
directories, `-D` for macros and `+NAME=value` for plusargs.

`--end-time 100n` bounds simulated time. `--timeout 5` allows five seconds
of wall time, including compilation. Set `--seed` for random tests
(default 0). Choose either `--vcd` or the design's own dump tasks.

The summary records the final tick, seed, completion reason, diagnostic
counts and verdict. Designs with assertion properties also report
per-instance results in `properties`. HDL `$error` and `$fatal` cause exit 3.
Use `--summary -` to send the summary to stdout and design text to stderr.

### HDL designs

For mixed-signal circuits, load HDL with `.hdl` in the netlist and use
`rspice run`. Pass plusargs after the deck, for example
`rspice run tb.cir +VERBOSE +N=4`. The first matching value wins.
See the [mixed-signal example](../../README.md#verilog-ams).

| Option | Effect |
| --- | --- |
| `--hdl-run-dir DIR` | Resolve HDL file operations here. Defaults to the deck directory for `run` and the working directory for `hdl run`. |
| `--hdl-unrestricted-io` | Allow HDL writes outside that directory. |
| `--hdl-delay-select` | Choose `min`, `typ` (default) or `max` for delay triplets. |
| `--hdl-path-delays` | Enable or disable module path delays. Enabled by default. |
| `--hdl-timing-checks` | Enable or disable timing checks. Enabled by default. |
| `--hdl-event-rounding` | For mixed-signal `run` only, map XSPICE events to the nearest HDL tick (`nearest`, default) or round down (`floor`). |
| `--hdl-output-bytes` | Limit retained diagnostics (default 16 MiB). Mixed-signal runs have a separate transcript budget of the same size. |

With `run -o FILE`, look for the HDL transcript in `<stem>.hdl.log`.
Truncating diagnostics leaves failure counts and the verdict intact.

## Verilog-A models (`compile-va`)

`rspice compile-va MODEL.va` checks the source and prints its interface.
Use `--backend native` to build an executable at the default parameters.
Run a connected circuit to check actual parameters and analysis support.

| Option | Effect |
| --- | --- |
| `--module NAME` | Select a module from a source with several definitions. |
| `-I DIR`, `-D NAME=VALUE` | Add a header directory or define a macro. |
| `-U NAME`, `--undefine NAME` | Remove a predefined macro before applying definitions. |
| `--show-usage` | Print netlist cards with one node per bus bit. |
| `--detailed` | Show branch stamp and Jacobian counts. |
| `--discipline-resolution` | Select `basic` (default) or `detail` before inserting converters. |
| `--limexp` | Select `strict` (default) or the legacy tangent above 80 with `legacy`. |
| `-o FILE` | Write a JSON interface with ports, parameters, bounds and diagnostics. |

The JSON interface uses schema version 3 for simple parameter bounds and
version 4 for interval sets. If a default depends on another parameter,
read `default_expression` when `default` is null.

`compile-va` searches beside the including file, then in `-I` directories,
configured `paths.veriloga_includes` and built-in headers. For `run` and
`check`, `-D` sets SPICE parameters. Set HDL macros on the source card.

### Checking an ideal relay

Save this module as `relay.vams`. The relay grounds `p` when `g` exceeds 0.5 V.

```verilog
module relay(p,g);
  inout p,g;
  electrical p,g;
  branch (p) sw;
  analog function real sample_pin;
    input x,k;
    real x;
    integer k;
    real slots[0:1];
    begin
      slots[k]=x;
      sample_pin=slots[k];
    end
  endfunction
  analog begin
    if (sample_pin(V(g),1)>0.5) V(sw)<+0;
  end
endmodule
```

In the same directory, save the pull-up circuit as `relay.cir`.

```spice
* Pull-up with an ideal shunt switch
.va "relay.vams" module=relay
V1 v 0 5
Vg g 0 0
R1 v p 1k
X1 p g relay
.dc Vg 0 1 1
.end
```

```bash
rspice compile-va relay.vams --show-usage
rspice check relay.cir
rspice run relay.cir --no-store -f csv -o relay.csv
```

| Gate voltage | `V(P)` | `I(V1)` |
| --- | --- | --- |
| 0 V | 5 V | 0 A |
| 1 V | 0 V | −5 mA |

## Health and capabilities

`rspice health --json` checks readiness with a small DC solve.
`--mode liveness` skips the solve. `rspice capabilities --json` lists
commands, analysis support, output formats, study versions and compiled
models. Use it to check the installation before submitting a batch.

<details>
<summary>Current CLI limitations</summary>

<!-- capability gaps: written from `rspice capabilities` by crates/rspice-cli/src/commands/capabilities/readme_gaps.rs -->

- `optimize`, `hbnoise` (partial): Available through typed study run requests and retained study result JSON; declarative run and flat-format adapters are not exposed.
- `study_files` (partial): Study check, plan and run accept version 2 and version 3 typed task graphs. Version 3 adds one sweep, corner or Monte Carlo axis and compiled Verilog-A source bindings. Retained results use version 1 and run summaries use version 1. Some advanced routes reject custom execution limits. Export supports selected task types.
- `pz-study` (partial): Sampled filters require a common clock and a maximum frequency below Nyquist. The delay-pade method is approximate. Its bound applies to the delay operator only.
- `hdl run` (partial): Use one digital top and ordered sources from the Verilog-2005 and SystemVerilog-2017 subsets. Use run with .hdl for mixed circuits. Use either --vcd or design-authored dump tasks.
- `netlist` (partial): One saved project test, single point, independent tasks and self-contained stimuli. Emits the deck, embedded HDL files and a JSON source map. No simulation or project edits.
- `compare --policy` (partial): Per-probe TOML limits and windows apply to numeric comparisons. Native VCD and typed FFT support JUnit but reject policies. Approval excludes policies and JUnit.
- `persistent_campaigns` (partial): campaign executes isolated independent SPICE decks from a version 1 TOML manifest with bounded local workers, aggregate JUnit and verified retry. Control scripts, external HDL and deck-directed writes are unsupported.
- `monte_carlo_continuation` (partial): run --monte-carlo supports indexed batches, checkpoint resume and complete merges for named DC voltages on one independent deck. Authored .MC cards support indexed START batches only.
- `saved_result_processing` (partial): Results inspect lists saved evidence. Transient waveform measurements and derived tables for external plots require a complete verified .rsr store.
- `partial_spectrum_conversion` (partial): Convert --fft-subset exports selected requests and frequency bins to JSON for inspection. Conversion, comparison and approval require the original complete transform.

<!-- end of capability gaps -->

</details>

## Configuration file

RSpice applies settings in this order, with later values taking priority.

1. Built-in defaults
2. User configuration
3. Project file (`.rspicerc` in the working directory)
4. Environment overrides
5. Netlist `.OPTIONS` for applicable simulation settings
6. Command-line options

The user file is `rspice/config.toml` under the platform configuration
directory, with `~/.rspicerc` as a fallback. On Linux the base is
`$XDG_CONFIG_HOME` or `~/.config`, on macOS `~/Library/Application Support`,
and on Windows `%APPDATA%`. Path lists accumulate across configuration
files. Unknown keys and invalid values exit 78.

`--config FILE` replaces the user and project files. With `--isolated`,
only explicit configuration and search paths apply alongside the input
files. Relative includes resolve beside the declaring file first. Isolation
controls configuration and lookup paths. It does not restrict filesystem
access.

<details>
<summary>TOML settings and shipped resource limits</summary>

The sample uses the default simulation and output settings. Omit
`[resources]` to size limits automatically for the host. To use the
shipped limits in CI, pass `--shipped-limits` or set `shipped_limits = true`
as shown below.

```toml
[simulation]
temperature = 27.0            # Celsius
max_iterations = 50
abstol = 1e-12
reltol = 1e-3
residual_reltol = 1e-3
min_timestep = 1e-12
# max_timestep = 1e-3         # unset by default
compress_waveforms = false
compression_tolerance = 1e-4
convergence_mode = "default"  # "fast" | "default" | "robust"

[output]
format = "raw"                   # default for -f/--format
show_progress = false            # default for --progress
# output_directory = "results"   # relative -o paths land here (created on demand)

[paths]
include_paths = []                      # extra .include/.lib search dirs for run/check/info
library_paths = []                      # extra .include/.lib search dirs for run/check/info
veriloga_includes = []                  # extra HDL include dirs for compile-va, hdl run, check and run

[resources]
shipped_limits = true                    # start from the engine's shipped limits
max_netlist_bytes = 67108864             # 64 MiB root deck
max_netlist_lines = 2000000
max_expanded_source_bytes = 268435456    # includes and retained multi-run decks
max_dependency_source_bytes = 268435456
max_external_data_bytes = 268435456
max_external_data_values = 25000000
max_shared_cache_bytes = 536870912
max_include_depth = 64
max_hierarchy_depth = 100
max_flattened_elements = 250000
max_circuit_nodes = 250000
max_matrix_unknowns = 250000
max_result_values = 100000000
max_parallel_workers = 64               # cap batch/analysis worker fan-out
max_batch_runs = 10000
```

`max_external_data_values` applies to the entire input before selecting
sections, signals or ranges. `max_result_values` also counts retained
measurements and reports. A limit violation exits 75.

</details>

### Environment variables

| Variable | Effect |
| --- | --- |
| `RSPICE_TEMPERATURE` | Default simulation temperature in °C |
| `RSPICE_OUTPUT_FORMAT` | Default waveform format |
| `RSPICE_INCLUDE_PATH`, `RSPICE_LIBRARY_PATH` | Search directories separated by semicolons on Windows or colons elsewhere |
| `RSPICE_SHIPPED_LIMITS=1` | Start from fixed limits |
| `RSPICE_MAX_<RESOURCE>` | Override an individual limit, for example `RSPICE_MAX_BATCH_RUNS` |

## Diagnostics

Use `--error-format json` to process stderr line by line. Look for
`error.category` and `error.code` on failure. Use `run_id` to match
diagnostics, summaries and measurement files from one invocation.
`--log-level` takes priority over `--verbose` and `RUST_LOG`. The default
log level is `warn`. `--quiet` suppresses routine logs.

### Phase timings

`run` and `check` accept `--timings FILE`. Use `--timings -` to send a
report to stderr. With JSON diagnostics, the report appears under
`timings` in a `rspice.timings` record.

<details>
<summary>Timing fields and units</summary>

The document identifies its `schema` (`rspice-timings/1`), `run_id`, `command`
and `netlist`. Durations are wall-clock seconds. Parallel workers can overlap,
so the individual phase times need not sum to `total_wall_s`.

| Fields | What they measure |
| :--- | :--- |
| `expand_s`, `parse_s`, `preflight_s` | Source and variant expansion, parsing, then planning and request checks |
| `flatten_s`, `build_s`, `circuit_builds` | Hierarchy flattening, remaining circuit construction and build count |
| `output_s` | Time writing result files |
| `operating_point` | DC `wall_s`, `solves` and `newton_iterations` |
| `linear_sensitivity` | Completed AC `forward_solves` and DC or AC output-adjoint `transpose_solves` for linear sensitivity. Excludes bias, iterative refinement and finite differences |
| `transient` | Totals over all transient runs, or null if none ran |
| `analyses` | For `run`, one entry per `analysis` with `wall_s`, build and output fields, `operating_point`, `linear_sensitivity` and `transient`. With multiple workers, attribution to individual analyses is approximate |

Within `transient`, `runs` counts integrations. `wall_s` excludes the initial
operating point. `accepted_steps`, `rejected_steps`, `newton_iterations`,
`factorizations` and `refactorizations` count solver work.

| Transient fields | What they measure |
| :--- | :--- |
| `device_evaluation_s`, `matrix_assembly_s` | Device evaluations and Newton matrix assembly |
| `linear_solve_s` | Includes factorization (`factor_s`), solving (`solve_s`) and backward error checks, refinement and fallback (`certificate_s`) |
| `convergence_check_s`, `residual_proof_s`, `truncation_s` | Convergence checks, residual restamping and timestep error control |
| `output_s`, `other_s` | Recording accepted samples and remaining time in the integration loop |

</details>

### Publication and interruption

Give each input, output and report a distinct path. The CLI publishes the
file summary last. A failed run can leave a previous summary intact.
Match `run_id` and check the exit code before using any files. Waveforms,
checkpoints and stores can survive a report failure.

The first Ctrl-C requests a cooperative stop. A second forces exit.
If a report fails after a simulation error, the original error determines
the exit and `error.publication` describes the additional failure.
Check the diagnostic for recovery paths.

## Exit Codes

Use the exit code to gate automation. With `--error-format json`,
`error.category` gives the failure category.

| Code | Category | Meaning |
| :--- | :--- | :--- |
| 0 | — | Command succeeded under the selected policy, including any applicable waivers |
| 1 | `compilation`, `conversion` | Verilog-A compilation or file conversion failed without a more specific category |
| 2 | `usage` | Usage error (invalid arguments, or warnings under `check --strict`) |
| 3 | `verification` | Unwaived measurement failure, missing required evidence, failed or unevaluable assertion, HDL `$error` or `$fatal`, failed energy checksum or comparison mismatch |
| 65 | `netlist` | Invalid netlist or singular topology found by `check` |
| 66 | `input_not_found` | Input file not found |
| 69 | `capability` | This build cannot execute a requested analysis, device or netlist construct |
| 70 | `internal` | Internal error |
| 73 | `output_commit` | A required artifact could not be published. Check the diagnostic for recovery paths. |
| 74 | `io` | I/O error outside a publication transaction (input read or console output failure) |
| 75 | `resource_limit` | A configured resource limit was exceeded |
| 76 | `persistence` | A checkpoint or other persisted artifact was written by an incompatible format version |
| 78 | `configuration` | Configuration error |
| 80 | `simulation` | Circuit construction or device evaluation failed, or an analysis returned a disallowed non-finite result |
| 81 | `solver` | The numerical solver failed |
| 82 | `convergence` | An iterative analysis exhausted its convergence strategy |
| 83 | `signal_unavailable` | A valid authored output symbol is absent from the produced result |
| 84 | `result_schema` | A produced result violates its own published schema |
| 85 | `materialization` | A materialized `.STEP`/`.TEMP` run disagrees with the plan that produced it |
| 86 | `storage_full` | Results storage filled. Check `error.path` for a retained [partial store](#streams-and-storage). |
| 124 | `timeout` | Run exceeded `--timeout` |
| 130 | `cancellation` | Interrupted (Ctrl-C) |

## CI integration

Run the following in Bash with `rc.sp` and a reviewed `golden.csv`.
The first failure stops the job.

```bash
set -e
rspice --isolated --shipped-limits check rc.sp --connectivity --strict
rspice --isolated --shipped-limits run rc.sp -o results.csv -f csv --timeout 600 \
  --summary run.json --report-format junit --report-file junit.xml
rspice compare results.csv golden.csv --abstol 1e-9
```

`--report-format` and `--report-file` go together. Use `junit` for XML
or `tap` for TAP. The report includes a run verdict and individual checks.
A waived failure can pass the job. To require all checks to pass without
waivers, also check `raw_passed` in the [run summary](schemas/run-summary-v7.schema.json).

### Plan a run in CI

```bash
rspice --isolated --shipped-limits run rc.sp -o results.csv -f csv --dry-run --summary plan.json
rspice --isolated --shipped-limits run rc.sp -o results.csv -f csv --summary run.json
```

`--dry-run` prepares the job without solving it. Read `expected_checks`
and the reserved destinations before execution. Match `plan_digest` across
the plan and the run. Each invocation has a different `run_id`.

## Migrating automation to 0.1

- Record `rspice --version --verbose` and `rspice capabilities --json`
  with the job. Check each document's `schema` and `schema_version`.
- In version 7 run summaries, `accepted` is the verdict after waivers
  and `raw_passed` is the verdict before waivers. Check `counts.verified`
  for limits that actually passed. `counts.measured` counts observations
  without limits.
- Read measurement CSV columns by name. Use `source.analysis_id` and
  `source.occurrence` in JSON to distinguish repeated checks.
- `compare` checks all golden sections by default. Review `coverage` and
  `sections` when filtering signals or sections.

[RSpice License](../../LICENSE)
