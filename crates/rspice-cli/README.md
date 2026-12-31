# rspice-cli

The `rspice` command-line simulator. It runs SPICE decks and typed studies,
sweeps corners and Monte Carlo populations, and compares results against golden
references, over the same `rspice-core` engine as every other RSpice surface;
its exit status is a verification verdict that automation can branch on. This
document is the reference for the shipped binary: commands, flags, output
files, configuration and exit codes. `rspice <command> --help` lists the same
flags.

```bash
cargo build --release -p rspice-cli      # lean binary in target/release
cargo build --release -p rspice-cli --features generated-veriloga-catalog
cargo install --path crates/rspice-cli --features generated-veriloga-catalog
```

The `--release` profile controls optimization. The separate
`generated-veriloga-catalog` feature adds compact models including Mextram,
PSP, BSIM-CMG and HICUM. A lean build rejects cards that need a missing
generated model with exit 80 and names the required feature.

`rspice --version` prints the version, target, profile and commit on one line.
`rspice --version --verbose` appends the catalog feature state and the generated
models compiled into this binary. For a deck's own model definitions, use
`rspice info circuit.sp --models --json`.

## Migrating automation to 0.1

Keep `rspice --version --verbose` and `rspice capabilities --json` with
each CI job. They identify the tested commit, target, profile, compiled
models and catalog feature.

* To [preview a job](#plan-a-run-in-ci), use `--isolated run DECK --dry-run`.
  Check that `plan_digest` agrees with the execution summary. A plan can
  identify work whose outputs depend on simulation.
* Require exit 0. Verification includes assertions, HDL failures, missing
  checks and implicit operating-point checks. A solved deck can still fail.
* For [version 7 summaries](schemas/run-summary-v7.schema.json), check
  `accepted` for the CI verdict and `raw_passed` before waivers. Match
  `run_id` across reports. Use `source.analysis_id` and `source.occurrence`
  to distinguish repeated checks. Read measurement CSV columns by name.
* Check measured values for limit coverage. Only `classification=verified`
  proves a limit passed. An observation without a limit is `measured`.
* [Compare](#comparing-results-compare) checks every golden section by
  default. Review `coverage` and `sections` after filtering. Use
  `--policy limits.toml --report-format junit --report-file checks.xml`
  for per-probe limits and test results. Native VCD checks distinguish X and Z.
* Reserve stdout for one receipt (`--summary -`) or one table
  (`-o - -f csv` or `-o - -f tsv`). Use `./-` for a literal filename.
  With `--error-format json`, read stderr one JSON record per line.
  A terminal diagnostic carries an `error` object. Failed publication
  can leave a previous job's files intact.

This example requires the single voltage limit in
[meas_pass.cir](tests/fixtures/cli_release/meas_pass.cir) to pass without
a waiver. Run it from the repository root with the selected binary on PATH.

```python
import json
import subprocess

command = ["rspice", "--isolated", "--shipped-limits", "run",
           "crates/rspice-cli/tests/fixtures/cli_release/meas_pass.cir",
           "--no-store", "--summary", "-"]
plan = json.loads(subprocess.check_output(command + ["--dry-run"]))
receipt = json.loads(subprocess.check_output(command))
if (plan["schema"] != "rspice.run.plan" or plan["schema_version"] != 1
        or plan["plan_digest"] != receipt["plan_digest"]):
    raise SystemExit("expected the planned job")
if (receipt["schema"] != "rspice.run.summary" or receipt["schema_version"] != 7
        or receipt["accepted"] is not True or receipt["raw_passed"] is not True
        or receipt["counts"]["verified"] != 1):
    raise SystemExit("expected one verified voltage limit")
```

[Study](#structured-studies-study) supports version 2 task graphs and
version 3 inputs with a single axis and Verilog-A bindings. Retained study
results and summaries still use version 1. Use
[`hdl run`](#standalone-verilog-hdl-run) for a standalone digital testbench.
See [capabilities](#health-and-capabilities) for analysis and saved-result
restrictions.

## Commands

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

### Global options

| Option | Effect |
| :--- | :--- |
| `-v`, `--verbose` | More console detail, and debug logging unless `--log-level` is set |
| `-q`, `--quiet` | Suppress progress and routine logs. Requested data, script prints, HDL output and errors remain visible |
| `--config FILE` | Use this configuration file instead of the user and project files |
| `--shipped-limits` | Start with the engine's fixed [resource limits](#configuration-file). Individual settings still apply, including environment overrides outside `--isolated` mode. |
| `--isolated` | Skip user and project settings, RSpice environment overrides and implicit search-path overrides. Keep explicit `--config`, `-I` and deck inputs. |
| `--log-level LEVEL` | `off`, `error`, `warn`, `info`, `debug` or `trace`; overrides `--verbose` and `RUST_LOG` |
| `--log-format FORMAT` | `text` (default) or `json` log records on stderr |
| `--error-format FORMAT` | `text` (default) or `json` diagnostics on stderr; `json` also selects JSON logs |

### Shell completions

`rspice completions SHELL` writes a script to stdout for `bash`, `zsh`,
`fish`, `elvish` or `powershell`. Regenerate the script after upgrading
RSpice. Each example loads completions in the current shell. Add the
indicated startup lines once to load them in future sessions.

**Bash**

```bash
rspice completions bash > "$HOME/.rspice.bash"
# Add this line to ~/.bashrc
source "$HOME/.rspice.bash"
```

**Zsh**

```zsh
rspice completions zsh > "$HOME/.rspice.zsh"
# Add these lines to ~/.zshrc. Skip the first two if compinit already runs.
autoload -Uz compinit
compinit
source "$HOME/.rspice.zsh"
```

**PowerShell**

```powershell
rspice completions powershell | Set-Content -Encoding utf8 "$HOME/rspice-completion.ps1"
# Add this line to the profile file named by $PROFILE
. "$HOME/rspice-completion.ps1"
```

### Netlist options

`run`, `check` and `info` share these options:

| Option | Effect |
| :--- | :--- |
| `-I`, `--include DIR` | Extra search directory for `.include` and `.lib` (repeatable) |
| `-D`, `--define NAME=VALUE` | Override or define a root-scope parameter (repeatable) |
| `--spice-dialect DIALECT` | Input profile for the root deck. Included files can declare their own dialect. |
| `--redefined-params MODE` | What a `.PARAM` defined twice in one scope means |

| Dialect | Semantics |
| :--- | :--- |
| `rspice` | Native RSpice profile. Also accepts `best` and `best_available`. |
| `ngspice` | ngspice expressions, source defaults, measurements and model selection |
| `xyce` | Xyce expressions, source defaults, measurements and model selection |
| `ltspice` | Partial support for LTspice operators, sources and measurement windows |
| `qspice` | Partial support for QSPICE sources and measurement windows |

All profiles use the native numerical policy by default. On `run`,
`--solver-policy rspice`, `--solver-policy ngspice` or `--solver-policy xyce`
chooses the numerical policy independently of the input profile.

`--redefined-params` follows Xyce: `ignore` or `usefirst` keeps the first
definition silently, `warning` (or `warn`) and `usefirstwarn` keep it with a
warning, `uselast` and `uselastwarn` keep the last definition silently or with
a warning, and `error` rejects the redefinition.

Pass `-` as the netlist path to read the deck from stdin; includes then resolve
against the working directory. `-D` values apply before conditional parsing and
expression evaluation, and subcircuit-local parameters keep their own scope.
Supply each name once, ignoring case. A sweep or Monte Carlo trial sets the
parameters it varies at each point. Other `-D` values stay in effect, including
parameters defined only on the command line. Expressions that depend on the
varied parameters are evaluated again at the new point.
Numeric flag values accept SPICE magnitude suffixes (`--pss-freq 2.4G`,
`--max-step 1u`, `-D RLOAD=4.7k`); `--temp` and `--sens-value` also take a
negative value as a separate word (`--temp -40`). A node named on the command
line is an authored node name, never a solver index.

### Output path identity

For commands that publish files atomically, keep each output path distinct
from every source, configuration file and other output. The CLI resolves
directory aliases and folds case on Windows and macOS. A separate hard link
is a distinct directory entry. Publishing to that name replaces the entry
and leaves the input file's bytes unchanged.

## Exporting a native project (`netlist`)

```sh
rspice --isolated netlist amplifier.rspiceproj --top user/top/schematic \
  -I models -o top.cir --summary top.json
rspice --isolated run top.cir --summary -
```

The first command reads the saved test and uses the application's design
projection, design rules and simulation preparation. It performs no solve
and makes no project edits. Omit `--top` to use the saved configuration's
root. An explicit top must name a saved schematic and agree with any active
configuration. Project include paths come first. Additional `-I` directories
are relative to the working directory. Linked library folders must resolve
with their saved identity. Use explicit paths under `--isolated`.

Keep the deck and its `<deck>.sources/` directory together. The deck contains
the expanded includes, selected model cards and deck-relative HDL directives.
The JSON receipt defaults to `<deck>.json`. Pass `--summary -` for one stdout
object. The `rspice.project.netlist` version 1 receipt records the prepared
source digest, project and deck SHA-256, resolved dependencies, model and HDL
bindings, hierarchy and one-based deck line origins in `source_map`.
An unresolved master or unreadable include fails preparation before files
are published. Use `--error-format json` for the failure details.

Export requires one saved test point, independent analyses and self-contained
stimuli. Embed HDL sources in the project and save pending model and library
edits first. Run-set sweeps, FFT, data-driven AC, dependent tasks, external
stimulus tables, saved bias loads and retained measurement references cannot
be carried in this standalone deck. Application result history, reporting
preferences and test-level acceptance policies stay with the project.

## Running a deck

`rspice run DECK` parses the deck, expands its variants and run axes, executes
its analyses and publishes what they produce. Every `run` option is in the flag
reference at the end of this section.

### Analysis cards

Without a `.control` block, `run` executes every physical analysis card in
authored order and then the transient post-processors. A deck that authors no
analysis runs a DC operating point. A title alone, a standalone HDL module and
an unclosed control block are input errors (exit 65). Load HDL with `.hdl`
inside a SPICE deck or use [`hdl run`](#standalone-verilog-hdl-run) for a
digital testbench. A required analysis unavailable in this build (for
example, `.HBAC`) stops the entire run before solving any sibling analysis,
variant or coordinate (exit 69). `check` reports the card as a warning and
`check --strict` exits 2.

| Card | Executes |
| :--- | :--- |
| `.OP` | DC operating point |
| `.DC` | DC sweep, with an optional second source |
| `.TRAN`, `.TR` | Transient, including transient noise |
| `.AC`, `.NOISE` | Small-signal AC and noise over a generated sweep, or over the frequencies of a `.DATA` table with `DATA=<table>` |
| `.DISTO` | Harmonic or two-tone distortion |
| `.TF`, `.PZ`, `.SENS` | Transfer function, pole-zero, and DC or AC sensitivity |
| `.SP` | S-parameters over ports declared by `portnum=` source annotations or named on the card; `DONOISE` adds port noise |
| `.STB` | Loop stability; `FROM=PSS` or `FROM=HB` measures it around a periodic steady state, switching converters included |
| `.DCMATCH`, `.ACMATCH` | DC and AC mismatch |
| `.PSS`, `.HB` | Periodic carriers: shooting steady state and harmonic balance |
| `.PAC`, `.PXF`, `.PNOISE` | Periodic AC, transfer function and noise around the nearest preceding `.PSS` or `.HB`; `FROM=` pins the family |
| `.PSTB` | Loop gain, crossover and margins at a probe around the nearest preceding `.PSS`, as `.STB FROM=PSS` measures them |
| `.PSP`, `.HBSP` | Periodic S-parameters between every port at every sideband, around the nearest preceding `.PSS` for `.PSP` and `.HB` for `.HBSP`; `DONOISE=YES` adds the noise waves, and `NOISEIN=` with `NOISEOUT=` the noise parameters |
| `.ENVELOPE` | Envelope following from the nearest preceding `.HB` |
| `.QPSS` | Quasi-periodic steady state |
| `.QPAC`, `.QPXF`, `.QPNOISE` | Quasi-periodic AC, transfer function and noise around the nearest preceding `.QPSS` |
| `.QPSP` | Quasi-periodic S-parameters around a preceding `.QPSS` |
| `.MC` | Monte Carlo |
| `.FOUR`, `.FOURIER` | Fourier analysis of the transient authored before the card, or of the first transient when none precedes it |
| `.FFT` | FFT of the deck's first transient |
| `.STEP`, `.TEMP` | Run axes: the other cards run at every coordinate |
| `.LIN SPARCALC=0` | Accepted; the deck's ordinary `.AC` runs. Every other `.LIN` form is refused |

`.AC`, `.NOISE`, `.TF`, `.SP`, `.STB`, `.PZ`, `.SENS` and `.DISTO` cards that
end in `ACTIMES=` or `CHECKPOINT=` linearize around a transient state instead
of the operating point.

The carrier a periodic or quasi-periodic card binds to is decided by the
canonical deck plan, the same binding the browser and engine-adapter surfaces
use. A dependent card whose carrier is missing, such as `.PSTB` with no
preceding `.PSS` or `.ENVELOPE` with no preceding `.HB`, refuses the deck before
anything is solved. Each carrier is solved once, and every card bound to it
reuses its exact numerical state.

### Control scripts

With `.control` regions, including those reached through `.include` and `-I`,
`run` executes their commands in order instead of the declarative cards:

- **Analyses:** `op`, `dc`, `ac`, `noise`, `tran`, `tf`, `pz`, `sens`, `disto`,
  `stb` and `dcmatch`. `run` executes the deck's declarative cards, including
  the AC and noise `DATA=` forms; a card of any other kind, or a small-signal
  card carrying `ACTIMES=` or `CHECKPOINT=`, fails the command.
- **Circuit and options:** `alter`; `option` or `options` for `reltol`,
  `abstol`, `vntol`, `gmin`, `chgtol`, `eventfluxtol`, `trtol`, `xmu`, `method`,
  `itl1`, `itl2`, `itl4`, `temp` and `tnom`, each applied atomically to later
  analyses; and `set`, which accepts `num_threads=N` to cap later parallel work
  and `noinit` to suppress the initial listing.
- **Flow:** `let`, `if`/`else`/`end`, `foreach`, `repeat`, `while`, `dowhile`,
  `break` and `continue` over scalars.
- **Presentation:** `print`, `plot` and `settype`.

Any other command fails with its source location. Each completed analysis is a
named dataset (`ac1`, `tf1`, `pz1`, `disto1`, …) with its own output artifact
(`results.ac-001.csv`, `results.ac-002.csv`), and a qualified expression such
as `abs(ac1.v(out))` reads an earlier one. Transfer-function datasets expose
`transfer_function`, `input_impedance` and `output_impedance`; pole-zero
datasets expose one-based `pole(i)` and `zero(i)` and the `dc_gain` and
`hf_gain` scalars; distortion datasets select a product with
`disto("2f1",i(V1))` or `disto("f1+f2",v(out))`, and `disto("2f1",frequency)`
is that product's physical frequency.

`print` writes complex samples to stdout, including under `--quiet`; with
`--summary -` the data goes instead to a companion `*.control-NNN.json` listed
in the summary's `outputs`. `plot` writes an SVG and a companion
`*.control-NNN.json` holding the exact samples, units and axes, beside `-o` or
else beside the deck. SVG plots need real expressions, so apply `real()` or
`abs()` to complex data. A failed script publishes none of its files.

Scripts run independently at every `.STEP` or `.TEMP` coordinate. Their
transients honour `--checkpoint`, `--resume`, `--tran-stop`, `.OPTIONS RESTART`
and `--compress` exactly as `.TRAN` cards do, and the deck's `.FOUR` and `.FFT`
cards post-process the transients a script runs.

### Analyses requested on the command line

Each of these flags replaces the deck's analysis cards with one analysis. They
are mutually exclusive, and none combines with a `.STEP` or `.TEMP` axis.
Because the deck's cards do not run, an authored `.PAC`, `.PXF`, `.PNOISE` or
`.ENVELOPE` cannot use a mode's carrier; author the `.PSS` or `.HB` in the deck
when a dependent card needs one.

| Flag | Runs | Related flags |
| :--- | :--- | :--- |
| `--monte-carlo N` | N Monte Carlo trials | `--mc-distribution`, `--mc-spread`, `--mc-param`, `--seed`, `--mc-start`, `--mc-checkpoint`, `--mc-resume`, `--mc-merge-only` |
| `--pss-freq F` | Periodic steady state at fundamental F; refused beside an authored `.PSS` | `--pss-harmonics N` (default 9), `--pss-tstab TIME` |
| `--hb-freq F` | Harmonic balance at fundamental F | `--hb-harmonics N` (default 9) |
| `--pz-input NODE --pz-output NODE` | Pole-zero between two nodes | `--pz-transfer voltage` (default) or `current` |
| `--sens-output NODE --sens-param NAME` | DC sensitivity of `V(NODE)` to one `.PARAM` | `--sens-value VALUE`, the nominal value (default: the deck's) |
| `--sparam "P1+,P1-,P2+,P2-"` | Two-port S-parameters over the deck's first `.AC` sweep; `0` names ground | `--sparam-z0 OHMS` (default 50) |

`--monte-carlo` varies what the circuit says varies: every spread it writes and
uses is drawn again in each trial, and nothing else moves (see
[`.MC`](#what-a-monte-carlo-run-varies)). A circuit that writes no spread has
all its `.PARAM` values varied by a Gaussian of 1 %. `--mc-distribution`
(`gaussian`, `uniform` or `worst-case`), `--mc-spread` (the relative sigma for
gaussian, the tolerance otherwise; default `0.01`, and `0` leaves the parameters
at their nominal values) and repeated `--mc-param` ask for that spread of the
parameters in any circuit, beside the spreads it writes. Trials run in parallel within
`resources.max_parallel_workers` rather than `-j`, and sampling is seed-stable,
so the statistics match a serial run exactly. Non-converging trials are dropped
from the statistics and counted; all trials failing is an error.

`--seed N` sets the seed of `--monte-carlo` (default 1), or overrides the seed
of every authored Monte Carlo card while keeping each card's run count, starting
trial, distribution, parameter selection and confidence settings. It is refused
before execution unless every run executes a Monte Carlo analysis.

### Splitting and continuing Monte Carlo

`--mc-start I` uses the same zero-based indices as an authored `.MC START`.
The last index must be below `resources.max_batch_runs` because earlier
draws still need to be generated. Keep the seed and the circuit fixed.
For example, the following runs cover trials 0 through 99 exactly once.

```sh
rspice --isolated run amp.cir --monte-carlo 40 --seed 7 --save "V(out)" --mc-checkpoint a.bin
rspice --isolated run amp.cir --monte-carlo 60 --mc-start 40 --seed 7 --save "V(out)" --mc-checkpoint b.bin
rspice --isolated run amp.cir --monte-carlo 100 --seed 7 --save "V(out)" --mc-checkpoint all.bin --mc-resume a.bin --mc-resume b.bin --mc-merge-only -o population.json -f json --summary progress.json
```

For a partial or interrupted run, repeat the intended full range, pass the
existing progress file to `--mc-resume` and omit `--mc-merge-only`. To
update it in place, use the same path for `--mc-checkpoint` and `--mc-resume`.
Resume solves only unfinished trials. Merge-only requires complete coverage
and runs no missing trials. Both modes reject duplicate and out-of-range
indices, corrupt checkpoint bytes, changed populations and incompatible
observation lists. Use `--dry-run` to check these inputs without writing.

Select one or more single-node voltages with repeated `--save "V(node)"`.
As in ordinary runs, this explicit list replaces the deck's output selection,
including probes from `.SAVE` and `.PRINT`. Checkpointing uses the engine's
versioned binary trial journal for one DC
deck with parameter variation. A plain deck or a single `.OP` is accepted.
Use ordinary `run` for authored `.MC` and other analysis cards, assertions,
measurements, run axes, Spectre statistics, control scripts, external HDL or
deck-directed file writes. Keep the same build, input files, configuration,
parameter bindings, sampling law, seed and ordered voltage list. Use immutable
inputs throughout a job.

The engine recomputes statistics over successful samples in trial order.
Completed statistical failures retain their index and count on resume.
Progress is replaced atomically at increasing intervals and flushed on
completion or cooperative cancellation. A forced kill can lose work since
the last replacement. A checkpoint is independent of result publication
and does not certify a passing run. In `--summary`,
`reproducibility.monte_carlo_checkpoint` identifies the population and
input digests. `monte_carlo_progress` records the saved digest and restored,
new, completed and pending counts. A finished population also reports
`statistical_failures`, including previously completed failures.

### Process corners

`--corners tt,ss,ff` runs the deck's own analyses once per corner. With
`--corner-lib FILE`, each corner's deck gains `.lib "FILE" <corner>` after its
title line. Without it every corner runs the nominal models, the sweep only
checks convergence, and the run warns with `NOMINAL_CORNERS`.
Corner names are letters, digits, `_` and `-`, unique
without regard to case. Outputs are tagged per corner (`res.csv` becomes
`res.tt.csv`), measurement names gain a `<corner>:` prefix, each corner keeps
its own report entry and failure category, and the run exits nonzero if any
corner fails. `-j` runs corners in parallel. `--corners` does not combine with
the analysis modes above or with a `.STEP` or `.TEMP` axis.

### Decks that expand into several runs

HSPICE `.ALTER` blocks and textual `.DATA` variants expand into a plan of
concrete decks, each parsed and solved independently. Each run tags its own
artifacts: `.ALTER` runs are named `base` and then by block title, `.DATA` runs
by table row, reduced to a file-safe tag (`out.csv` becomes `out.base.csv`,
`out.hot.csv`, `out.tbl_row_1.csv`). `-j N` runs the plan on N workers, and
`-j 0` on every core up to `resources.max_parallel_workers`; an explicit request
above that ceiling is refused rather than clamped, and with more than one worker
the console shows one status line per run. A failing run does not stop the
rest, as in HSPICE: every run lands in the reports, and the exit status
reflects the whole plan. `resources.max_batch_runs` bounds the plan, counting
every variant, corner and run-axis coordinate.

`.PREPROCESS ADDRESISTORS` writes its derived Xyce-compatible deck beside the
input as `<input file name>_xyce.cir`. It needs a file-backed deck, and it is
refused in an `.ALTER`, `.DATA`, corner or `.STEP` deck, where one sibling file
cannot represent several rewritten decks.

### Measurements and the exit status

`.MEAS` and `.MEASURE` statements evaluate against every analysis that produces
data:

- **TRAN:** node voltages, branch currents as `I(name)`, and time as `TIME`, so
  `FIND TIME WHEN V(out)=...` works
- **DC:** the sweep, with the swept value as the abscissa
- **AC:** `V(x)`/`VM(x)` magnitude, `VDB(x)`, `VP(x)` phase in degrees, `VR(x)`,
  `VI(x)` and the matching `I…` forms, with frequency addressable as
  `FREQUENCY`, `FREQ` or `TIME`
- **NOISE:** the `ONOISE` and `INOISE` spectral densities (also `*_SPECTRUM`)

`GOAL=value [TOL=value]` turns a measurement into a check; `TOL` defaults to
`max(1% of |goal|, 1e-12)`. Under `--spice-dialect xyce`, the continuous
measurements `TRAN_CONT`, `DC_CONT`, `AC_CONT` and `NOISE_CONT` accept
`FAILVALUE=value`: a record fails when `abs(raw_value) >= FAILVALUE`, a
non-finite value or threshold fails closed, and the stream passes only when it
produced at least one record and every record passed. Each record is reported
on its own, with its raw value, threshold, verdict and event or trigger/target
coordinates; JUnit and TAP name it `name[record N]`. With `--compress`,
measurements still read the exact accepted samples.

A failed `.MEAS` normally exits 3. `--allow-failed-meas` can waive a failed
row from an analysis that ran, including a missed goal or a trigger that
never fired. For example, a missed `.MEAS TRAN` trigger can be waived after
a transient run. An `.MEAS AC` on a transient-only deck has no AC data.
Its placeholder has `source.analysis_id="unevaluated"` and still fails
verification. Missing checks, assertion failures, HDL errors and failed
energy checksums also remain failures.

By default, `run` exits 80 on a NaN or Inf result. `--allow-nonfinite`
permits those values where the output format supports them. It leaves
measurement checks and solver errors in force.

The console prints measurements by default. `--meas-file FILE` writes JSON,
or CSV with `--meas-format csv`, with enough digits to recover each stored
value exactly. Waived measurements retain their failed verdicts.

### HDL designs

For a deck with Verilog sources, these options control the HDL run.

| Option | Effect |
| :--- | :--- |
| `+PLUSARG …` | Plusargs after the netlist (`rspice run tb.cir +VERBOSE +N=4`) for `$test$plusargs` and `$value$plusargs`; they precede the deck's `.options hdl_plusargs`, and the first match wins |
| `--hdl-run-dir DIR` | Directory that relative HDL file paths resolve against (default: the deck's directory) |
| `--hdl-output-bytes BYTES` | Invocation-wide limit per channel for transcript text and retained HDL diagnostics, default 16 MiB |
| `--hdl-unrestricted-io` | Let HDL file writes leave the run directory |
| `--hdl-delay-select WHICH` | Which value of each HDL `min:typ:max` expression the design elaborates with: `typ` (default), `min` or `max`; it takes precedence over the deck's `.options hdl_delay_select` |

A positional argument after the netlist that does not begin with `+` is a usage
error. Analog `$stop` ends the simulation with a reason and exit 0. An HDL
`$error` or `$fatal` fails the run with exit 3. [For analog tasks](../rspice-veriloga/README.md#analog-output-and-control),
`$error` lets the simulation continue and `$fatal` ends it. A violated
`.ASSERT` at `LEVEL=ERROR` or an assertion that cannot be evaluated also
gives exit 3. Results are kept, and the text report ends with one row per
violated assertion. With `-o FILE`, the designs' console transcript is also
written as `<output stem>.hdl.log`. When `--summary -` or `-o -` reserves
stdout, design text goes to stderr. With `--error-format json`,
the CLI wraps that text in diagnostic records.

The byte limit applies to whole transcript records and separately to retained
diagnostic records including their source metadata. The summary reports retained
bytes, omitted records and bytes, and severity counts in `hdl_output`.
Workers share both budgets. Once either fills, scheduling can affect which
records fit. Run headers and the truncation marker are outside the transcript
budget. The limit leaves live console delivery unchanged. At zero, a requested
transcript with output is replaced by a truncation marker. The summary keeps
counts and the first omitted failure location per run in `omitted_hdl`.
Omitted errors and fatals still fail the run and appear in JUnit and TAP.

A testbench's `$fatal` stops only its own run. The summary marks its later
analyses as skipped and records the reason. Other variants keep running.
A multi-run transcript groups output by run in plan order, even with
`--jobs`. An interrupt or timeout cancels the entire invocation.

### Noise sweep memory

Use `run --quiet --no-store` for a generated `.NOISE` sweep when you need
only the output and input-referred spectra. For flat exports without
output directives, measurements or a control script, the solver skips
source histories and can split the frequencies across workers.
RAW exports still integrate each source in order, keeping only two
frequencies of detail at a time. JSON,
`.DATA` tables and requests for contributor signals keep full detail.

### Phase timings

Both `run` and `check` accept `--timings FILE` for a JSON phase report.
`--timings -` sends the report to stderr. Choose separate paths for inputs,
results, reports, timings and the potential HDL transcript. A timing write
after an incomplete parse can create a new file but cannot replace an
existing one because the full set of source files may still be unknown.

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

### Plan a run in CI

```sh
rspice --isolated --shipped-limits run amp.cir -o wave.csv -f csv --dry-run --summary plan.json
rspice --isolated --shipped-limits run amp.cir -o wave.csv -f csv --summary run.json
```

`--dry-run` prepares the concrete variants and reserves their destinations.
It stops before solving, running HDL tasks or publishing simulation outputs,
reports and timings. The sole output is a `rspice.run.plan` v1 document on
stdout by default, or in the file selected by `--summary`. A zero exit means
preparation succeeded. It says nothing about numerical convergence or the
outcome of a check.

The plan lists the run and analysis identities, axis values, applicable
assertions, named measurements and output reservations. Some reservations
are conditional. For example a transcript exists only if HDL emits text, and
implicit sweeps can choose between one table and coordinate files once the
signal schemas are known. Consult `reproducibility.dynamic_work` for work
that depends on simulation. `expected_checks` counts statically required
cards, with a separate count for measurements that carry numerical targets.
A continuous measurement can emit several rows.

Both documents carry a unique `run_id` and a stable `plan_digest`. Compare
the latter for the same invocation options and input contents. It uses the
study format's canonical SHA-256 encoding and excludes elapsed time, process
identity, plan versus execution mode and the summary destination. Files
under the deck directory use relative names in the digest. When the
working directory contains the deck, this also applies to files elsewhere
under that directory, such as `../ci.toml` for `decks/amp.cir`. The
`reproducibility` record includes dependency hashes, effective settings
keyed by each plan run's `settings_id`, seeds, overrides, configuration
sources, feature flags, worker count, limits and waivers. HDL plusargs
contribute a digest without disclosing their text. A completed summary's
`artifact_digests` covers result files as they are written. Persistent
transient stores keep their own digests in `stores`. Request the plan or a
summary to enable hashing.

Use an immutable input directory for the lifetime of the job. For each
dependency, `basis: "text"` hashes the decoded UTF-8 source as parsed,
including the complete source of a selected library section. This can
differ from a checksum of the original file for UTF-16 or BOM-prefixed
sources. `basis: "bytes"` hashes a deferred external file at preflight
under the external data budget. `basis: "candidate"` with a null digest
identifies an absent search candidate. The CLI checks for disappearance
and changes in size or modification time during preparation. It cannot
detect every concurrent edit to a file opened later by the engine.

### `run` flag reference

Output and reports:

| Flag | Effect |
| :--- | :--- |
| `-o`, `--output FILE` | Result file, or `-` for one CSV or TSV table on stdout |
| `--no-store` | Discard the working transient store after writing the output |
| `-f`, `--format FORMAT` | `raw`, `ascii`, `csv`, `tsv`, `json`, `hdf5` or `vcd` (default: `output.format`, else `raw`) |
| `--save SIGNAL` | Export only these signals, replacing the deck's `.SAVE`, `.PROBE`, `.PRINT` and `.PLOT` selection (repeatable; `V(out)`, `V(a,b)`, `I(v1)`, `@m1[id]`, `all`) |
| `--expand-buses` | With `-f vcd`, write each digital-bus member as its own one-bit `$var` |
| `--compress`, `--compress-tol TOL` | Decimate the published transient waveform within TOL (default `1e-4`) |
| `--meas-file FILE`, `--meas-format FORMAT` | Write `.MEAS` results as `json` (default) or `csv` |
| `--report-file FILE`, `--report-format FORMAT` | Write a `junit` or `tap` CI report; each flag requires the other |
| `--summary FILE` | Write a JSON run summary, or print it to stdout with `-` |
| `--dry-run` | Prepare without solving and write a JSON plan to stdout or the `--summary` destination |
| `--allow-failed-meas` | Waive failed measurement rows from analyses that ran. Missing work still fails. |
| `--allow-nonfinite` | Permit NaN or Inf in analysis results where the output format supports them |
| `--progress` | Show a progress bar during transient analysis |

Execution:

| Flag | Effect |
| :--- | :--- |
| `--timeout SECONDS` | Abort after this long (exit 124); transient and DC sweeps stop at the next safe point |
| `-j`, `--jobs N` | Workers for `.ALTER`/`.DATA` variants and corners (default 1; `0` for every core) |
| `--temp CELSIUS` | Simulation temperature; refused beside a `.TEMP` or `.STEP TEMP` axis |

Solver:

| Flag | Effect |
| :--- | :--- |
| `--maxiter N` | Newton-Raphson iteration limit |
| `--reltol TOL` | Relative tolerance |
| `--abstol TOL` | Absolute tolerance for both node voltages and branch currents |
| `--voltage-abstol TOL`, `--current-abstol TOL` | Voltage (`VNTOL`) or current absolute tolerance alone; each takes precedence over `--abstol` |
| `--charge-abstol TOL` | Charge tolerance (`CHGTOL`) |
| `--event-flux-abstol TOL` | Flux-linkage conservation tolerance at physical transient events, in weber-turns (`EVENTFLUXTOL`, default `1e-24`) |
| `--residual-reltol TOL` | Relative residual tolerance for equation convergence checks |
| `--gmin G` | Initial GMIN for convergence aids |
| `--trtol TOL` | Transient truncation-error tolerance (`TRTOL`); 2 by default, 7 with `--spice-dialect ngspice` |
| `--min-step TIME`, `--max-step TIME` | Transient timestep bounds |
| `--integration-method METHOD` | `trap` (the default), `gear`, `euler` or `trapgear` (trapezoidal, switching to Gear-2 on ringing) |
| `--convergence MODE` | DC convergence preset: `fast`, `default` or `robust` |

For short pulses, RSpice schedules both edges of behavioral comparisons
whose inputs are fixed by ideal inline PWL drives. This includes repeated
waveforms, differential voltages, affine expressions and static gain stages.
Tracing stops after 64 terminal-pair lookups per comparison. Each gain stage
adds a lookup for its input pair. Resolving a differential voltage through
two grounded drives takes three lookups including the original pair.

If tracing exceeds that limit, or the input is nonlinear or depends on the
circuit solution, a pulse can fall entirely inside one step. Set `--max-step`
well below the shortest pulse, then halve it and check that edge times
and delivered charge agree.
For a 400 ns pulse, start with `--max-step 20n` and compare with `10n`.

Transient state:

| Flag | Effect |
| :--- | :--- |
| `--tran-stop TIME` | Override the `.TRAN` stop time without editing the deck |
| `--checkpoint FILE` | Save the transient integrator state when the run completes, or where `--tran-stop` interrupts it |
| `--resume FILE` | Continue a transient from a checkpoint using the byte-identical deck |

The analysis-mode, corner and HDL flags are described above. Command-line
values override the deck's `.OPTIONS`, which override the configuration file;
`--convergence` replaces the deck's stepping and damping controls, and without
it the configured `convergence_mode` is the base those controls refine.
Tolerances, timesteps and `--timeout` must be positive and finite, `--gmin` and
`--mc-spread` non-negative, and `--min-step` no larger than `--max-step`.

## Output files

With `-o FILE`, `run` publishes machine-readable results in the `-f` format:
`raw` (binary SPICE rawfile), `ascii` (ASCII rawfile), `csv`, `tsv`, `json`,
`hdf5` or `vcd`. A relative `-o` path lands in `output.output_directory` when
the configuration sets one.

### Files requested by the netlist

For `.control` redirects, `.WAVE` and `.SAVEBIAS`, pass
`--deck-output-dir results`. Create the directory and any subdirectories
first. These output paths must be relative to that directory. Use
`--replace-deck-files` only for a trusted deck that needs to overwrite or
append to existing files. `.LOADBIAS` still reads its input relative to
the deck.

To export Xyce tables, measurements and step files, use
`rspice run deck.cir --spice-dialect xyce --xyce-output-dir results`.
Use a fresh, existing directory. RSpice skips existing files with a warning.
Selecting a dialect alone does not request these files. Choose either
`--xyce-output-dir` or `-o FILE`.

### Harmonic balance spectra

By default, `-o` exports one-sided peak phasors. Add `--hb-two-sided` for
positive and negative frequencies. Xyce output files always use two-sided
bins. For example, a 1 V peak cosine contributes 0.5 V to each of the two
bins. The DC component stays the same.

### Artifact naming

Every artifact is namespaced by the canonical identity the planner minted for
the analysis that produced it, so nothing a deck publishes can overwrite
anything else it publishes:

```
<output stem>[.<run label>][.<coordinate>].<analysis id>.<extension>
```

- `<analysis id>` is `<family>-<NNN>`, one-based in authored source order:
  `op-001`, `tran-001`, `ac-001`, `ac-002`, `four-001`, `pss-001`, `pac-001`,
  `pxf-001`, `pnoise-001`, `env-001`. A deck with exactly one analysis and no
  run axis writes to the `-o` path unchanged.
- `<coordinate>` appears only under a `.STEP`, `.TEMP` or `.DATA` axis. It is
  the deterministic coordinate identity `run_<32 hex>_<NNN>`, derived from the
  coordinate's semantic axis assignment, so it does not change when the
  authored order of the axis values does.
- `<run label>` appears only for an outer `.ALTER` or textual `.DATA` variant.

`.FOUR` publishes one artifact per operand, because it evaluates one spectrum
per operand: `.FOUR 1k V(out) I(V1)` writes `four-001` and `four-002`.

### `json`: the shared typed result document

`-f json` publishes the shared `rspice-analysis-result` document, the typed
result the browser and engine-adapter surfaces also publish. It carries
the analysis instance, the coordinate and topology fingerprint it was produced
at, typed axes, one series per signal with a descriptor (canonical name, display
spelling, kind, unit, value type and owner), family-specific scalars and a
per-family payload. A sample that does not exist is encoded as absent, never as
zero, and a channel the output selection did not retain keeps its descriptor
and says so.

- `.SP DONOISE` writes the scattering sweep and, beside it, a port-noise
  document under the same analysis identity (`out.json` and
  `out.port-noise.json`, or `out.sp-001.json` and `out.sp-001.port-noise.json`
  in a multi-analysis deck). It carries the noise covariance, its reference
  temperature and the `4kT` thermal reference, and for a two-port the `Rn`, `F`,
  `Fmin` and `Sopt` figures at every frequency.
- `.PAC`, `.PXF`, `.PNOISE`, `.PSTB`, `.PSP`, `.HBSP` and `.ENVELOPE` documents name the `.PSS`
  or `.HB` instance they were computed around as their parent analysis. The flat
  formats carry that pairing only in the artifact names.
- `.SENS` attributes each derivative to the parameter rather than to a device,
  with its nominal value and normalized derivative. A card's specifications are
  one filter list: a glob selects a device, one owner's parameter (`M1:W`,
  `RMOD:*`) or a vector, and only `PARAM:<glob>` selects design parameters,
  whose rows are named `PARAM:<NAME>`; `--sens-param` uses the same
  `PARAM:<NAME>` identity. A specification that selects nothing is refused by
  name.
- `.FFT` publishes its own bundle (`schema_version: 3`) beside its parent
  transient, with the transform settings and a status per request: `"complete"`
  for a computed spectrum, or `"incomplete-history"`, with the available time
  range and no bins, when the transient finished before the requested window.
  CSV, TSV, RAW and HDF5 carry the same status contract.

### `csv`, `tsv`, `raw`, `ascii`: the flat authored projection

These formats carry the columns the deck's `.PRINT`, `.PLOT` and `.SAVE` cards
select, in authored order and exactly as authored, including a column a card
deliberately repeats. They cannot represent an absent sample, so the
coordinate-set manifest below carries missingness for them.

| Mode | Contents |
| :--- | :--- |
| `.OP` | `signal,value` rows |
| `.DC`, `.TRAN`, `.AC`, `.NOISE` | Node and branch columns over the family's own scale; `.TRAN` adds a `D(node)` column per digital event net and an `E(node)` column per real event net, each holding its value until the next event |
| Aggregated axis sweep | One row per coordinate, node voltages as columns |
| `.FOUR` | One row per harmonic: frequency, magnitude, phase, DC component, THD |
| `.MC`, `--monte-carlo` | Per-trial samples over `trial_index`, statistics, histograms, confidence states and campaign context |
| `.PSS`, `--pss-freq` | One period of the steady-state waveforms |
| `.HB`, `--hb-freq` | Complex spectrum per node over the harmonic frequencies |
| `.PAC` | Complex node and branch columns per retained sideband (`V(out):sb0`), scaled by `PACMAG`, over the offset frequency, then the fundamental and each sideband's frequency in Hz; `INCLUDEDC=NO` omits sideband zero |
| `.PXF` | Complex transfer columns `<signal>:sb<in>->sb<out>` over the offset frequency |
| `.PNOISE` | Real densities over the offset frequency: `output_noise` (V²/Hz) and each source's `contribution:<label>` around a driven carrier; `phase_noise` (dBc/Hz) and the `output_noise` (V²/Hz) it puts on the probe around an autonomous one |
| `.ENVELOPE` | The continued slow-time trajectory, shaped like a transient table |
| `.PSP`, `.HBSP`, `.QPSS`, `.QPAC`, `.QPXF`, `.QPNOISE` | The primary result series; selecting an unavailable sample fails, and JSON keeps the full evidence |
| `.STB`, `.PSTB` | Complex `loopgain`, `loopgain_mag_db`, `loopgain_phase_deg` and the `stb:` evidence columns |
| `.TF` | Gain, input impedance, output impedance |
| `.PZ`, `--pz-input` | `pole(i)`/`zero(i)` complex columns, `dc_gain`, `high_frequency_gain` and the `pz:` evidence columns |
| `.SENS`, `--sens-output` | `dV/d(param)` columns: one point for DC, a series over frequency for AC |
| `.DCMATCH` | Output statistics and per-contributor `sigma_parameter(…)`, `sensitivity(…)`, `contribution(…)` and `share(…)` columns, each named `<scope>:<instance>/<parameter>` |
| `.DISTO` | `peak(<product>:<signal>)` phasors and each product's `frequency(<product>)` |
| `.SP` | `S_i_j` complex columns and `Z0(port)` reference impedances in ohms; Touchstone instead when `-o` ends in `.sNp`, `.snp` or `.ts` |
| `--sparam` | `S11`, `S21`, `S12`, `S22` and `Z0(1)`, `Z0(2)`; Touchstone instead when `-o` ends in `.s2p`, `.snp` or `.ts` |

A numbered `.sNp` name writes Touchstone version 1 and must match the
network's port count; `.snp` and `.ts` write Touchstone 2.0, which also carries
unequal port reference impedances. Touchstone cannot hold `.SP DONOISE`
covariance, so noise results need another format. TF, pole-zero, sensitivity,
DC-mismatch and periodic-stability results reach HDF5 through a general
`table` section that keeps the analysis identity, the coordinate and each
column's quantity type.

### `vcd`

A Value Change Dump of the transient's event timelines: one `wire` per
digital event node and one `real` per real event node under `$scope module events`,
at the times the events happened rather than on the analysis grid. Each event
time is rounded to the nearest femtosecond, VCD's finest tick, so an A/D
crossing the analog solution dated between two femtoseconds moves by less
than half of one. The `$timescale` is the coarsest period that keeps every
rounded time an integer tick, so a run whose edges land on nanoseconds is
written `1 ns`. Two values of one signal at different times that would share
one tick, and a duration that no timescale can span, are refused rather than
merged. A net an HDL reads or drives (an A/D output feeding an HDL input, an
HDL output, a net between HDL instances) is written as the HDL saw it: each
change at the HDL's nearest tick of the design's finest `timescale`
precision, and of several changes on one tick (the HDL's delta cycles) the
last. Such a dump is written at that precision, the tick the HDL's own
`$dumpvars` uses, so the two dumps line up; the result and the rawfile keep
the physical instants, and the rawfile's event plots carry the precision, so
`convert --to vcd` of a rawfile writes the same dump. VCD has
four bit states and no drive strength, so the level survives and the
strength band does not.

A declared digital bus, such as a vector discrete port of a mixed Verilog-AMS
module, is written as one `$var wire N` named `bus [msb:lsb]`, bits most
significant first and `x` for a member not yet stated, with no member scalars
beside it. `--expand-buses` writes the members as N one-bit `$var`s instead,
and every other format refuses that flag. It is the same dump
`WasmResultHandle.toVcd()` in the browser writes, and the one
`convert --to vcd` builds from the same run's rawfile or typed document.

Only a transient captures events, so every other analysis refuses `-f vcd`. A
transient that captured no event node publishes an empty dump and says so on
stderr.

### `hdf5`

One document per analysis, whose section group is named by the analysis
identity rather than by the result family, so repeated cards cannot collide.
The group declares its family in its own `section_type` attribute, and the root
carries `analysis_id` plus, for an axis coordinate, `coordinate_id`,
`coordinate_tag`, `coordinate_assignment`, and `topology_fingerprint`.

### Coordinate sets

`.STEP`, `.TEMP` and `.DATA` axes publish one artifact per coordinate and
analysis, plus two manifests:

- `<output stem>.step_schema.json` (version 3) groups by analysis instance. It
  records the union of the coordinates' signal schemas and, for each
  coordinate, its ID, topology fingerprint, artifact filename and a validity
  bitmap over the union. A signal a conditional removed is omitted from that
  coordinate's artifact and marked invalid; it is never inferred from another
  coordinate or written as zero.
- `<output stem>.run_set.json` is published last and names every artifact of
  the complete set, so a reader that finds it can load everything it names.

The set is one transaction: a failed or cancelled run leaves either the
previous complete set or nothing. An implicit axis sweep whose topology and
signal schema are identical at every coordinate keeps a single aggregated table
instead.

Every analysis family runs under a run axis. An authored `.MC` card under
`.STEP` or `.TEMP` runs at every coordinate, with its random stream derived from
the authored seed and the coordinate's identity, so each coordinate reproduces
exactly whatever else ran and no two coordinates draw the same variation vector.
`.MC N START n` (or `START=n`) runs the batch that begins at zero-based trial
index `n`: `.MC 100 START 1000 SEED 42` runs trials 1000 to 1099, and the same
deck, seed, distribution and coordinate replay the same samples. Exports keep
the original `trial_index`, with gaps where trials failed.

#### What a Monte Carlo run varies

The circuit decides. Every spread it writes is drawn again in each trial by
exactly the law written, and nothing else moves:

- `agauss`, `gauss`, `aunif`, `unif`, `mc`, `flat`, `rand` and two-argument
  `limit` in a `.PARAM`, an element value, a `.MODEL` line or a subcircuit
  parameter. A `.PARAM` is drawn once, a model once for all its devices, a model
  inside a subcircuit once in each instance, and an element's own value once for
  that element. `gauss(x)` and `flat(x)` with one argument are LTspice's: a
  Gaussian with the sigma `x`, and a uniform value between `-x` and `x`.
- `DEV` and `LOT` after a parameter of a `.MODEL` line, as in
  `BF=100 DEV=10% LOT=5%`. `DEV` gives each device of the model a deviation of
  its own and `LOT` gives all of them the same one, in percent of the parameter
  or in its own unit without the `%`; both are uniform unless the line or
  `.OPTIONS DISTRIBUTION` says otherwise, `/GAUSS` makes the value one sigma of
  a Gaussian cut off at three, `/name` takes a `.DISTRIBUTION`, and a number
  ties deviations together: `LOT/3` is the same draw in every model that names
  3, and `DEV/3` the same draw for every parameter of one device that names 3.
- `.TOLERANCE` lines and the statistics block of a Spectre netlist.

A spread that no device uses, such as one in an included library, does not
count. A circuit that writes no spread has all its `.PARAM` values varied by a
Gaussian of 1 %. `DIST`, `GAUSS`, `UNIFORM`, `WORSTCASE`, `SPREAD` or `PARAMS` on
the `.MC` card ask for that spread of the parameters in any circuit, beside the
spreads it writes. A parameter with a spread of its own keeps that one alone, so
it cannot be named after `PARAMS`. `WORSTCASE` also puts every `DEV`, `LOT` and
`.TOLERANCE` at one of its two ends, a Gaussian one at one sigma.

The report names each quantity that varied and its law, and says so when nothing
in the circuit varies.

### Checkpoints and compression

`--checkpoint`, `--resume` and `--tran-stop` need an executed `.TRAN`. When a
run holds more than one transient, coordinate, variant or corner, the checkpoint
base gains the same identity components as the result artifacts (for example
`state.tran-001.chk` or `state.tt.chk`), so no run overwrites or resumes another
run's state; pass the same base to `--resume`. Scheduled `.OPTIONS RESTART`
files keep these names too. Resume inputs are reserved before anything is
published, so results and reports cannot replace them even when a run fails. To
renew a checkpoint in place, pass the same base to both `--resume` and
`--checkpoint` with a separate result destination.

When `--checkpoint` interrupts a run before the deck's stop, resuming preserves the
original step sequence if the adaptive solver lands on `--tran-stop` naturally.
If a proposed step would pass that time, the solver forces a landing before
trying the longer step. The grid can then differ even when an uninterrupted
run would have rejected the longer step and retried at the requested time.
When an independent source corner lies one floating-point step above
`--tran-stop`, both segments use the source's exact time. If a wider gap
still prevents a separate landing, the solver refuses the checkpoint before
stepping past it. Extending past the deck's stop also uses a new step sequence.

For XSPICE restarts, keep the same build, circuit, models and simulation
settings. A supported event network restores the driver and node values,
pending events and analog history together. Every participating model must
support restart. For example, a native ADC, digital buffer and DAC can
resume a delayed edge. A file-backed `d_source` cannot resume because its
external stimulus rows are outside the checkpoint. The CLI reports this
before replacing an existing checkpoint.

`--compress` decimates only the published transient waveform and prints the
worst reconstruction error it accepted beside the compression ratio. `.MEASURE`,
`.FOUR` and `.FFT` are evaluated on the exact accepted trajectory first, so
their artifacts are identical with and without the flag; every sample an
authored `.OPTIONS OUTPUT INITIAL_INTERVAL` lattice names is kept exactly, and
`.OPTIONS RESTART` files are written from the accepted trajectory.

### Reserved columns

Flat exports and `convert` keep typed evidence in reserved, dimensionless
columns, so a CSV or RAW file keeps what the JSON document states:

| Column | Meaning |
| :--- | :--- |
| `<name>:unavailable(<reason>)` | `1` beside a missing scalar whose absence is proven: `positive_infinity`, `negative_infinity`, `no_crossover` or `empty_domain` |
| `<name>:sensitivity_status` | Per sample: `0` available, `1` zero output, `2` nondifferentiable magnitude, `3` outside the representable range |
| `<name>:monte_carlo_status` | A missing statistic: `1` empty population, `2` insufficient samples, `3` unrepresentable result |
| `mc:identity:…` | Exact text, integer and unit identities of a Monte Carlo report, text hex-encoded as UTF-8 |
| `stb:pole(N)`, `stb:completed(…)`, `stb:circuit_stability(…)`, `stb:circuit_poles(…)` | STB natural poles in rad/s, and the completion, stability and pole-spectrum verdicts |
| `pz:…` | Qualification of a pole-zero root set |

A CSV or TSV file whose layout cannot be inferred from its headers ends with one
metadata record: `# RSpiceTableLayoutV1` marks each column as real or as the
real or imaginary part of a complex signal, and `# RSpiceTableLayoutV2` declares
the analysis, title and each column's name, kind, quantity and unit. Other table
readers should skip that record. RAW files carry the same metadata in numbered,
hex-encoded `Option:` chunks.

## Independent deck campaigns (`campaign`)

Use a TOML manifest when jobs have independent inputs and verdicts. Paths
start beside the manifest. For example, save this as `suite.toml`.

```toml
schema_version = 1

[[jobs]]
id = "amp"
deck = "decks/amp.cir"
defines = ["gain=10"]
includes = ["models"]

[[jobs]]
id = "offset"
deck = "decks/offset-mc.cir"
seed = 17
```

```sh
rspice campaign suite.toml -j 2 -o build/first
rspice campaign suite.toml -j 2 -o build/second --retry build/first/campaign.json
```

Supply a **new** output directory on each invocation. Job IDs are unique
ignoring case, with 1–64 ASCII letters, digits, underscores or hyphens.
Windows device names are reserved. Only `id` and `deck` are required.
`defines`, `includes` and `seed` follow `run -D`, `-I` and `--seed`
respectively. Set `seed` only for a deck that runs Monte Carlo.

Campaigns always use isolated configuration. Explicit `--config` still
applies. Each worker runs one job at a time with a single engine worker.
`-j 0` selects available parallelism within the configured limit. The
batch limit bounds the manifest and each job's own expansion. Keep inputs
immutable while a campaign runs. Jobs cannot depend on campaign outputs.
SPICE includes, library sections, model cards, sweeps and assertions follow
`run`. Use separate `rspice run` invocations for HDL, control scripts,
restart or deck-directed writes. Those can access files at runtime outside
the dependencies known during preparation.

Each executed job writes JSON results and a run summary in its own
directory when available. The aggregate `junit.xml` lists every job once
in manifest order. The final `campaign.json` records invocation and job
identities, counts, status and exit codes. Independent jobs continue on
failure. The first failing job in manifest order determines the exit code
unless the campaign is interrupted. A publication error is also reported.

Retry requires the same manifest path and job IDs. Failed jobs and changed
plans run again. Changes to a deck, model, include, parameter, seed,
configuration or build identity invalidate reuse. Builds without a known
commit always rerun. Matching jobs reuse the original producer directory
after verifying its summary and every result digest. Retain those directories
at their original paths. Missing, moved or altered evidence fails verification
of the prior result. To recompute all jobs, omit `--retry`.

## Structured studies (`study`)

A JSON study names a circuit and a graph of typed analysis tasks. Existing
version 2 graphs still run unchanged. Set `schema_version` to 3 to add an
axis or explicit model bindings.

```json
{
  "schema_version": 3,
  "id": "54dac9d3-e7c4-46d3-b2ae-9db058426b19",
  "circuit": { "path": "circuits/divider.cir" },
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

| Command | Effect |
| :--- | :--- |
| `rspice study check STUDY` | Validate the study, its captured circuit sources, typed settings and dependency graph without solving |
| `rspice study plan STUDY` | Also report the prepared task order, stable instance IDs, configuration digests, and source and snapshot digests |
| `rspice study run STUDY -o RESULTS` | Execute the graph and publish a `rspice.study.results` document or a `rspice.study.index` with one results file per point |

All three take `--timeout SECONDS` and `--json`, which prints one versioned
document even under `--quiet`; a validation failure prints `valid: false` and
exits nonzero. `study run --progress-json` writes versioned task-start, progress
and completion records to stderr and switches logs and errors to JSON, so
stderr stays machine-readable.

- The study `id` is a nonzero UUID that namespaces task identities; keep it
  and each task's `id` when editing settings or labels. Task names are
  case-sensitive and hold 1 to 128 ASCII letters, digits, dots, underscores or
  hyphens. `depends_on` names prerequisites explicitly, and array order breaks
  ties between independent tasks.
- Unknown fields, repeated task names, missing or cyclic dependencies and
  task-specific numeric settings an analysis cannot honour are errors.
- `circuit.path` is relative to the study file, so a study cannot come from
  stdin, and `circuit.include_search_paths` are relative to the circuit's
  directory; configured include and library paths also apply. The circuit
  supplies devices, models, options, measurements and saves. Analysis cards and
  control scripts in it are refused, because the study owns the task graph.
- Study tasks cannot retain `.MEAS OP` or continuous measurement collections
  such as `.MEAS TRAN_CONT`. Preparation rejects these cards. To collect
  them, include the corresponding analysis card in the deck and use
  `rspice run divider.cir --meas-file measurements.json`.
- `analysis` uses the typed representation the RSpice application executes.
  `Pac`, `Pxf`, `Pnoise` and `Pstb` tasks also need a matching `periodic` object
  with `kind` and complete `settings`. Bind a sweep, corner or Monte Carlo
  experiment through the top-level `axis`. Task-level sweeps remain unsupported.
  SOA, optimization and HB-noise analyses are available as study tasks.
- The study's `numeric` defaults apply to the tasks that consume them, and each
  task's `numeric` overrides them; the configuration's `[simulation]` settings
  belong to `run`. `[resources]` limits are captured in the prepared snapshot
  and enforced during execution, and a task whose analysis cannot enforce
  custom limits is refused with capability `study.execution_resource_overrides`.

### One axis per graph

Add one of these `axis` objects to the study. Each coordinate executes the
same named graph. Supply the swept parameter in the circuit, or name
sections of a library relative to the circuit for the corner axis.

```json
{"kind":"sweep","parameter":"RLOAD","values":[900,1000,1100]}
```

```json
{"kind":"corner","library":"devices.lib","sections":["slow","fast"]}
```

```json
{"kind":"monte_carlo","start":0,"trials":10,"seed":42,"parameters":["RLOAD"],"distribution":"uniform","spread":0.05}
```

Monte Carlo accepts finite, nonzero global parameters. `spread` gives the
relative standard deviation for `gaussian` or the relative tolerance for
`uniform` and `worst_case`. The seed and trial number determine each draw.
Inspect `points[].coordinate` in the plan before launching a large run.
The batch limit counts all tasks
across all coordinates, and the dependency, expanded source and retained
evidence budgets cover the complete study. With an axis, `-o` names a version 1
index. Keep each point file beside that index and verify its `sha256` before
use. A point stores its coordinate in `preparation.coordinate`. The index
retains the full axis once.

### Verilog-A bindings

For a source defining module `Load` and a circuit containing `Xload out 0 sink`,
replace the example's `circuit` object with the following.

```json
{
  "path": "circuits/divider.cir",
  "include_search_paths": ["headers"],
  "models": [{"path":"load.va","module":"Load","alias":"sink"}]
}
```

The CLI compiles the named source and its headers during preparation.
Module selection is case-sensitive. Each alias must be unique under SPICE
case folding. Use letters, digits and underscores with a letter or underscore
first. The source path is relative to the circuit. Headers resolve beside
the including file, then through the declared search paths and configured
`paths.veriloga_includes`. A `compile-va` interface report cannot serve as
the source. Check the selected module and artifact digest in `models.bindings`
and source closure in `models.sources` in the plan.

### Results and task outcomes

See [Exporting a saved study task](#exporting-a-saved-study-task) to inspect
and convert a retained result or one point from a study index.

The results document embeds the typed study, the preparation report, the exact
netlist each executed task used, and the retained typed results with their native
payloads, complex samples, units, result digests and prepared-run receipt.

Both the summary and the results document include `success` and
`task_outcomes` in execution order. Each task has an authored `id`, stable
`instance_id`, `status` (`passed`, `failed` or `skipped`), `success` and
a failure or skip `reason`. An error-level assertion, an unevaluable assertion,
an HDL or safe operating area failure, or a failed authored measurement fails
the task and the run. Dependents are skipped and name the failed prerequisite.
Independent tasks continue. Warning-level violations and unavailable optional
STB margins remain visible without failing the task.

A completed verification failure exits 3 and atomically publishes the failed
run with its evidence, including failed measurements. Use the task outcome
to gate CI. The nested native `analysis.success` records solver completion
so a converged waveform remains available after a failed check. A skipped
task has no executed netlist or waveform. Validation, solver, storage and
publication errors leave the previous output intact, as do Ctrl-C and
`--timeout` (exit 130 and 124). An output cannot replace any input file.
`retention.disk_per_run_bytes` bounds the retained evidence and final
document. A study with a `save_policy` and no `retention` uses the 10 GiB
Preferences default.

## Checking a deck (`check`)

`rspice check DECK` validates without simulating. It expands every `.ALTER` and
`.DATA` variant and every `.STEP` or `.TEMP` coordinate, and for each one:

- validates every analysis request, including AC and noise `DATA=` tables,
  which must exist, hold one frequency column of finite rows, and fit the
  configured limits;
- resolves every output symbol `.PRINT`, `.PLOT`, `.SAVE` and `.PROBE` name, so
  an undefined `V(x)` or `I(rbogus)` is an error;
- reports a loop of ideal voltage sources or inductors as an error, and a node
  connected only to current sources as a warning;
- builds the circuit with external runtimes stubbed out, under the selected
  dialect, the configured settings and the coordinate's own options and
  temperature, so native, code-model and Verilog-A construction errors fail
  validation;
- reports parser diagnostics and Verilog-A compiler warnings, with their
  original source locations, as warnings.

Both `check --json` and `run --summary -` include a `warnings` array. Mixed
designs can report inferred or default supplies (`INFERRED_BOUNDARY_SUPPLY`,
`DEFAULT_BOUNDARY_SUPPLY`), built-in converter levels (`DEFAULT_CONVERTER`)
and inherited HDL timescales (`VA-UNIT-TIMESCALE-INHERITED`). These records
remain available with `--quiet`. Add `--error-format json` for structured run
diagnostics on stderr.

| Option | Effect |
| :--- | :--- |
| `--connectivity` | Also warn about nodes with one device terminal (`TOPOLOGY_ONE_DEVICE_TERMINAL`) or no DC path to ground (`TOPOLOGY_NO_DC_PATH`), and about parts of the circuit that no element connects to ground, with the node each one's voltages are then measured from (`TOPOLOGY_ISOLATED_PART`) |
| `--models` | Also warn about undefined model references |
| `--strict` | Fail on any warning (exit 2) |
| `--converters` | Also list the converters the build inserts on mixed-signal boundaries, one row each: the node, the port that meets it, what it converts (`A→D`, `D→A`, `A↔D`, or `A→R`, `R→A`, `A↔R` with a real port), the module, the rule that chose it, the supply, and the parameters the connect statement set. With `--json`, the document's `converters` array holds each record, with its instance and every parameter's value and source (an infinite value is `null`) |
| `--json` | Print one `rspice.check` document: `valid` follows the non-strict verdict, and `strict_valid` is false whenever there are warnings |

Validation errors exit 65, and the process error lists every issue, so the cause
survives a redirected stdout. Control scripts are checked without running them:
every command needs a handler, and literal OP, AC and TRAN requests are
validated in every branch. Arguments built with `$` substitution get a
`CONTROL_DYNAMIC_ANALYSIS` warning, because their values exist only at run time.

## Inspecting a netlist (`info`)

`rspice info DECK` summarizes the parsed deck without elaborating or simulating
it: title, element counts by kind, analysis and measurement counts, and parser
diagnostics.

| Option | Adds |
| :--- | :--- |
| `-d`, `--detailed` | Each element's nodes and typed device or source specification |
| `--models` | Each model's type and parameters |
| `--hierarchy` | Root instances with their connections and overrides, and each subcircuit definition with its ports, defaults, local parameters and instance references, by scope |
| `--params` | Effective root parameter bindings, including strings, complex values and analysis-dependent expressions |
| `--json` | Print one `rspice.info` document |

In JSON the reports are `element_details`, `models` and `model_definitions`,
`subcircuits` and `hierarchy`, and `params` and `parameter_definitions`; a
report whose flag is absent is `null`. `params` holds real numeric values only,
while `parameter_definitions` is the complete typed list. A value that needs
expression or model evaluation is `null` beside its expression or model
reference: `info` evaluates nothing for a particular instance, does not expand
references recursively, and draws no statistical sample.

## Comparing results (`compare`)

`rspice compare RESULT GOLDEN` detects each format by extension. It recognizes
`.csv`, `.tsv`, `.json`, `.h5`, `.hdf5`, `.vcd`, Touchstone `.sNp`, `.snp` and
`.ts`, and `.rsr` results stores. Other extensions are read as rawfiles.
A binary rawfile can be checked against a CSV golden. The golden defines the
contract:

- a golden variable missing from the result fails, unless `--ignore-missing`;
- at least one dependent signal must match, even with `--ignore-missing`.
  JSON `num_signals` counts the dependent series compared. `num_variables`
  also counts the independent coordinate for waveform tables.
- a point-count mismatch fails, so a truncated result cannot pass on its
  overlap, unless `--allow-truncated`;
- a finite sample passes when its absolute error is at most `--abstol`
  (default `1e-9`) or its error relative to the golden value is at most
  `--reltol` (default `1e-6`); against a golden zero only `--abstol` applies;
- the scale (time, frequency or sweep) is not in signal units, so it passes
  only within `--reltol` of the golden value and never by `--abstol`, and a
  golden zero needs an exact zero;
- NaN never matches, undefined samples must sit at the same positions on both
  sides, and every compared signal needs at least one pair of defined samples;
- units must match exactly, including the case of SI prefixes (`mV` is not
  `MV`), and no unit conversion is performed;
- complex data compares as separate `Re(..)` and `Im(..)` series.

Two VCD files compare on their native timelines. Signal names, scopes,
aliases and bus ranges are case sensitive. Logic states 0, 1, X and Z
must match exactly. Real-valued channels use the numeric tolerances.
Timescales are normalized to integer femtoseconds. Changes on one signal
at the same tick retain their order. Repeated assignments of the held
value and ordering across independent signals do not affect the verdict.
Missing assignments and gaps in recording fail verification.

Comparing a transient `.rsr` results store with VCD uses the same native
event projection in either order, including the first recheck after approval.
Only digital and real event timelines are covered by a VCD reference.

JSON reports `projection=native_events`, each file's timescale and tick
range, and up to ten differing events with their original state values.
The `tick` field uses the golden tick when present, otherwise the result
tick. The exact time in `femtoseconds` is a decimal string. `num_points`
counts comparisons of initial values and transitions across signals.

| Option | Effect |
| :--- | :--- |
| `--variables VAR` | Compare only these signals (repeatable; see `convert`) |
| `--ignore-missing` | Waive missing probes while still requiring shared dependent signals |
| `--lossy-table` | Explicitly compare VCD as samples against a table. X and Z both map to 0.5, same-tick changes collapse to the last assignment, and alias and bus declarations are flattened. JSON reports `projection=lossy_table` and `losses`. Incompatible with `--bless` |
| `--allow-truncated` | Waive a row-count mismatch and compare the overlap |
| `--interpolate` | Resample the result onto the golden's scale: analog signals linearly, digital and real event signals by holding their last value. The result must cover the golden range, within four ULPs at the endpoints; nothing is extrapolated |
| `--fail-fast` | Stop at the first difference |
| `--policy FILE` | Require numeric probes and override tolerances or golden-coordinate windows with TOML |
| `--report-format junit --report-file FILE` | Publish a JUnit report alongside the text or JSON verdict |
| `--json` | Print one `rspice.comparison` document |
| `--section NAME_OR_INDEX` | Select one result from a RAW, HDF5 or Touchstone container (see `convert`) |
| `--bless` | Accept the result as the new golden |

By default, comparison verifies every golden section in RAW, HDF5 and
Touchstone containers. Sections match by exact name and occurrence. Each
uses its own coordinate grid, so a noise comparison checks the spectrum
and the integrated totals separately. Use `--section` for one section,
including comparison against an extracted CSV. The JSON `sections` report
lists matched, excluded, missing and untested sections with details for
the first 100 matched sections. Point counts sum across those compared.
When both selected sections have names, those names must agree even for
an index selector. A single result can compare across file formats whose
default section names differ when no selector is given.

JSON `coverage` gives the first and last coordinates on each side and lists
matched, excluded, missing and untested signals. Each list counts every item
and names the first 100. The `raw_passed` flag records the outcome before
waivers. `waived_count` counts waived missing probes and row-count mismatches,
with up to ten examples and the responsible switches in `waived_problems`.
`comparison_passed` reflects those waivers. `accepted` includes explicit approval.

Reports keep exact mismatch counts and maximum errors, and show the first ten
differences in JSON and five in text. Unwaived mismatches exit 3.
`--bless` reopens the staged golden under its proposed filename, checks the requested selection and
verifies every source channel of that projection at zero tolerance before
publishing the captured bytes. With no golden yet it creates one. Except for
results stores, input and golden must share a format. Approval excludes `--section` and
refuses a Touchstone destination name that would change the decoded network,
such as a two-port `.s2p` renamed `.s1p`.

To replace a golden after reviewing an intentional change, run this
command manually outside CI.

```sh
rspice compare results.csv golden.csv --bless
```

The candidate and golden must be distinct paths. A coordinate-only candidate,
a shorter time span or a candidate missing a requested or existing reference probe cannot be promoted,
even if ordinary comparison permits missing probes or truncated data.

When a file is promoted, JSON includes an `approval` object with `verified`,
`projection`, `source_coverage`, `sections`, `timeline`, signal and point counts,
and the SHA-256 digests of the old and new primary file in `old_sha256` and
`new_sha256`. An absent predecessor has a null digest. The top-level comparison
still reports the original differences. A passing comparison leaves an existing
golden unchanged and returns `blessed=false` and `approval=null`.

For stepped RAW, those digests cover the RAW file alone. The companion log's
step assignments appear in the section names under `approval.sections`.
All sections are verified, with up to 100 names shown. Changing just a step
assignment makes the old section missing and prevents replacement even when
the RAW file digest is unchanged.

For a transient results store (`.rsr`), `compare` and `--bless` require one
completed run with a matching manifest and a verified digest. A store is
promoted in the golden's format. Use `convert` to inspect the recoverable
prefix of an interrupted run. The diagnostic `results_store_unverified`
explains why that data cannot serve as a reference.

Typed results compare by identity. FFT bundles compare request by request and
cannot be interpolated, and an incomplete spectrum never passes. STB,
pole-zero, Monte Carlo, sensitivity and DC-mismatch results include their
reserved evidence columns, so a changed verdict fails whatever the tolerances.
An older flat baseline without those columns verifies only what it retains;
regenerate it for a complete comparison.

### Per-signal comparison in CI

For a transient RAW reference, save this policy as `limits.toml`. It requires
the source current over the full trace and checks the output voltage from
1 µs through 5 µs inclusive. Every other compared signal keeps the global
tolerances. Omit `section` when comparing two unlabelled tables such as CSV.

```toml
schema_version = 1
required = ["I(V1)"]

[[signal]]
name = "V(out)"
section = "Transient Analysis"
unit = "V"
axis_unit = "s"
abstol = 1e-4
reltol = 0.001
start = 1e-6
stop = 5e-6
```

Each rule requires an exact quantity, including its complex part when
applicable. Names follow the comparator's normal case and quantity rules.
Use the exact reference section label from `sections.details`. A rule
without a section applies wherever the quantity matches and must run at
least once. `required` is shorthand for rules with only a name. Any omitted
limit inherits its command-line value. A sample passes when either
tolerance is met. Coordinates still have to agree over the complete grid,
subject to the usual interpolation and truncation options. Unit declarations
require matching units on both inputs, with no scaling. Windows use the
golden coordinates after interpolation. Native VCD and typed FFT comparisons
support JUnit but require their own comparison semantics and reject policies.

Invalid TOML, overlapping rules, inverted windows and negative or nonfinite
tolerances exit 78. Missing required probes (even with `--ignore-missing`),
excluded requirements, wrong units and windows without samples exit 3.
Policies and JUnit reports both conflict with `--bless` (exit 2). A missing
reference remains an input error.

With either option, JSON `checks` and JUnit share ordered case IDs, section
indices, probe names, status and evidence. Numeric checks record the effective
limits and units, matched points, ignored golden rows, tested range and
maximum absolute deviation with its zero-based index and coordinate.
JUnit records waived or skipped probes as skipped and includes the JSON
check in `system-out`. A verification failure still publishes reports.
Use a fresh results directory for each job so an input or configuration
error cannot leave an old report in the upload path.

In Bash, keep both files and return the original status even with `set -e`.

```bash
reports=$(mktemp -d)
status=0
rspice compare actual.raw golden.raw --policy limits.toml --json \
  --report-format junit --report-file "$reports/checks.xml" \
  >"$reports/comparison.json" || status=$?
printf 'Comparison reports in %s\n' "$reports"
exit "$status"
```

In PowerShell, capture the native exit code before invoking any other tool.

```powershell
$reports = New-Item -ItemType Directory -Path ([guid]::NewGuid().ToString())
rspice compare actual.raw golden.raw --policy limits.toml --json `
  --report-format junit --report-file "$reports/checks.xml" > "$reports/comparison.json"
$status = $LASTEXITCODE
Write-Host "Comparison reports in $reports"
exit $status
```

## Working with saved results (`results`)

Keep the `.rsr` directory that a transient run writes beside its output.
You can then inspect signals, try a new measurement, or export an expression
for a plotting program without the original netlist or another solve.

```sh
rspice run rc.sp -o wave.csv -f csv
rspice results inspect wave.rsr --json
rspice results measure wave.rsr --meas "peak MAX V(out) FROM=0 TO=1m" \
    --meas "rise TRIG V(out) VAL=0.5 RISE=1 TARG V(out) VAL=4.5 RISE=1" --json
rspice results derive wave.rsr --expression "V(in)-V(out)" --expression "V(out)" -o plot.csv
```

`inspect` also reads the formats accepted by `convert`. It lists dependent
signals, units where known, axis ranges and the kind of evidence in each
section. For RAW, HDF5 and Touchstone use `--section` with a name or one-based
index. VCD inspection preserves integer ticks, widths and aliases. A sampled
table, a spectrum or a VCD cannot establish the original accepted transient
rows. Only a completed store with matching manifest, segment digest and
transient metadata supports `measure` and `derive`.
For a stopped, recovered or standalone segment, `inspect` can list the
readable rows with integrity notes and `remeasurable: false`. An empty
prefix or a digest mismatch is an error.

Give one `.MEAS TRAN` body per `--meas`. Supported forms include MIN, MAX,
PP, AVG, RMS, INTEG, FIND, WHEN, DERIV and TRIG/TARG. Use numeric bounds
within the stored time range. Defaults that would replace missing values
are rejected. A missing probe or crossing, insufficient coverage or a failed
GOAL/TOL check exits 3. To plot a derived waveform, repeat `--expression`
for each real expression and choose a `.csv`, `.tsv` or `.json` destination
outside the source store. The time column contains the accepted time points.
If a saved-result expression evaluates to infinity or NaN, processing exits
3 before publishing the table or reporting a measurement. A real finite
value of `1e50` remains valid.
Use recorded signals and numeric literals. These commands cannot reconstruct
unsaved device state, original deck functions or discarded probes.

Each subcommand accepts `--json` for a single version 1 document on stdout
(`rspice.results.inspect`, `rspice.results.measure` or `rspice.results.derive`).
The measurement report distinguishes `measured` (no limit) from `verified`
(passed an explicit limit). It counts failed limits and missing values
separately. A failed goal retains the measured value. An unknown unit is
null. Use `--error-format json` for separate diagnostics on stderr.

### Exporting a saved study task

Use the `rspice.study.results` version 1 JSON from `study run`. The circuit,
study input and model files can be offline. For a sweep, open the result
file for the point you want. Inspect it first to find the task and signal
names, then export one sampled table.

```sh
rspice results inspect retained.json --json
rspice convert retained.json gain.csv --section response --variables "V(out)" --to csv
```

`--section` takes the exact, case-sensitive task ID. A numeric ID is a
name too. Conversion requires a selection for a multi-task study. Both
commands check the entire input against the configured external byte,
numeric value and result limits, and validate the retained run, its task
identities and result digests before selecting a task.

CSV, TSV, JSON, HDF5 and binary or ASCII RAW support an operating point,
a single DC sweep, and transient, AC or noise traces on a common grid.
AC export uses the original complex samples. Transient node voltages use
`V(node)`. Keep the study JSON for native checks, event histories and other
analysis-specific data. Tasks without a supported table are listed with
`native_only` or `unavailable` fidelity. Skipped tasks have no samples.
You can still export a solved waveform after a failed check. Conversion
reports a diagnostic in this case. Use the inspected task `status` and
`reason` or the original study exit code for verification.

## Converting results (`convert`)

`rspice convert INPUT OUTPUT --to FORMAT` converts a result to `raw`, `ascii`,
`csv`, `tsv`, `json`, `hdf5` or `vcd`; Touchstone is read but not written. The
input format is detected by extension, as for `compare`, unless `--from` names
it. Complex AC data survives every round trip (`Re(..)`/`Im(..)` column pairs
in CSV and TSV, `Flags: complex` in rawfiles, real and imaginary arrays in JSON
and HDF5), declared signal and coordinate units are preserved, and RAW and HDF5
keep an explicit validity mask, so an undefined sample stays distinct from
zero. An operating point is a one-sample result and converts like any other; an
empty coordinate is refused when the file is read.

| Option | Effect |
| :--- | :--- |
| `--variables VAR` | Keep only these signals (repeatable). A bare name such as `clk` must resolve to a unique quantity. Use `V(clk)` or `D(clk)` to disambiguate. SPICE ignores case. HDL operands retain case and exact spelling resolves otherwise ambiguous selectors |
| `--start VALUE`, `--stop VALUE` | Clip the scale; `--start` must not exceed `--stop` |
| `--section NAME_OR_INDEX` | Select an exact study task ID. For RAW, HDF5 or Touchstone, select an exact section name or a one-based index. Required for multiple sections and refused on ordinary single-table inputs |
| `--expand-buses` | With `--to vcd`, write each bus member as its own one-bit `$var` |
| `--fft-subset` | Export selected requests or frequency bins from a typed FFT to partial JSON |

FFT conversion keeps complete transforms by default. To inspect a band or
extract bins for a separate plot, select by original request ID or unique
signal name. You can repeat `--variables`. The inclusive bounds select bin
centers in hertz, with no interpolation or renormalization.

```sh
rspice results inspect wave.fft.json --json
rspice convert wave.fft.json band.json --to json --fft-subset --variables fft-002 --start 1k --stop 4k
rspice results inspect band.json --json
```

Each selected result in `rspice.fft.subset` version 1 has an `original` object
with the original ordinal, signal, units, sampling, window and transform
calibration. Its `spectrum.bins` keeps the original indices and values.
The document declares `partial: true` and omits full-spectrum metric values.
Empty selections and unavailable requests fail. Subsets cannot be compared,
approved or converted as complete transforms. Use the original artifact for
those operations. Inspection checks the original window gains, so the sum
of their point counts must fit `max_external_data_values`. FFT output to
VCD is unsupported.

Typed periodic, distortion, STB, pole-zero,
Monte Carlo, sensitivity and DC-mismatch results keep their response identities
(`<signal>:sb<index>`, `<signal>:sb<in>->sb<out>`, `peak(<product>:<signal>)`)
and reserved columns. Inputs must be regular files (a symlink to one is
accepted); each is validated in full against `max_external_data_bytes` and the
value budgets before anything is selected or written, and a refused conversion
leaves an existing destination unchanged.

Use a destination distinct from the input and its resolved path.
Conversion and approval also refuse destinations inside an input results store.

For example,
`convert mixed.raw grid.csv --to csv --section "Transient Analysis"` takes the
sampled grid of a mixed-signal result, and
`convert mixed.raw events.vcd --to vcd` keeps its complete event timelines.

LTspice stepped RAW plots expose each run as a section. For example,
`convert sweep.raw first.csv --to csv --section 1` extracts the first run.
Re-encoding the whole plot with `--to ascii` or `--to raw` preserves the
`stepped` flag and all run boundaries. When the source log supplies step
assignments, conversion and approval preserve those assignments in a
companion `.log` beside the destination. Matching logs stay untouched.
Use a fresh destination if an existing log conflicts. For clipping with
`--start` or `--stop`, select a single run.

Touchstone input (`--from touchstone` for another extension) reads version 1
and 2.0 files with RI, magnitude/angle or dB/angle data, full or triangular
matrices, and LF, CRLF or CR line endings. Omitted option fields default to GHz,
S, magnitude/angle and 50 ohms, and only the first option line counts, as the
specification requires. Reference impedances stay numeric `Z0(port)` columns, so
equal coefficients with unequal references do not compare equal. A file with
noise data has a `network` and a `noise` section.

### VCD conversion

`--to vcd` writes an event dump rather than a table. A rawfile carrying event
plots and a typed JSON result document hold the timelines themselves and
convert exactly, producing the file `run -f vcd` publishes. Any other source is
converted from its grid `D(node)` and `E(node)` columns, which is lossy: `0`,
`1` and `0.5` become `0`, `1` and `x`, with one change per level held, and the
drive strength those columns already dropped is not recovered. Sampled time
coordinates in `s`, `ms`, `us`, `ns`, `ps` or `fs` are converted to seconds,
and `--start` and `--stop` are always in seconds; clipping keeps the held value
of every selected signal at `--start`. A bus selector accepts the bus name, its
declared range or one bit (`D(top.data[7:0])`, `D(top.data[3])`); without
`--expand-buses`, selecting one bit keeps the whole vector and prints a note.

Converting from `vcd` builds a table whose rows are the dump's distinct ticks:
each signal holds its last value, `x` and `z` become `0.5` in a digital column,
a vector becomes one `D(bus[k])` column per bit, and a real signal stays
undefined until its first value. VCD-to-VCD conversion keeps the original
integer timeline.

## Verilog-A pole-zero studies (`pz-study`)

Ordinary `rspice run` uses exact continuous-time descriptors for `.pz`. An
`idtmod` integrator admits a local descriptor when its DC integrand is zero
and the phase is strictly inside its wrap interval. A wrap endpoint,
nonstationary trajectory or transient-state bias cannot establish that
local branch. Transport delays and sampled filters need an explicit study.

Use a netlist with one `.pz` card and a fresh operating point. For example,
`.pz in 0 out 0 cur pz` asks for both poles and zeros of a current-driven
input and voltage output. The port and mode rules are the same as for
`run`. Each command emits a separate report to standard output. There is
no result-store or resume path. `.control`, `ACTIMES` and `CHECKPOINT` are
unsupported here.

```sh
rspice pz-study sampled.cir --method sampled --max-hz 400 --json
rspice pz-study delayed.cir --method delay-pade --max-hz 50 --max-operator-error 0.003
```

* **Sampled** reports dimensionless z roots and H(1) for the `zi_*`
  difference equations. All filters must share one sample period and
  first sample time. Output ramps must settle within one period. Each site
  reports its transition width. Surrounding circuitry must be algebraic. The band must lie strictly below Nyquist. A 1 ms clock has
  a 500 Hz Nyquist frequency. For AC reconstruction evaluate at
  `z = exp(j 2π f T)`. Stable poles lie inside the unit disk. This model
  excludes intersample behavior and spectral images.
* **Delay Padé** approximates each transport factor `exp(-s τ)` with
  `(1-s τ/2)/(1+s τ/2)`. The poles and zeros in rad/s belong to this
  approximation. At 1 ms a single such factor has a pole at −2000 and
  a zero at +2000. The complex error of each delay operator is bounded
  by `(2π f_max τ)^3 / 12` over the requested band. A site over tolerance
  fails the study. Feedback can amplify operator error, so the bound
  provides no guarantee about circuit gain or root locations.

`--json` emits `rspice.pz-study.v1`, with the method, domain, band,
per-instance site data and roots as real/imaginary pairs. An unrequested
root set is null. The `reference` object contains `frequency_hz` and complex
`gain` as a real/imaginary pair from a solve of the same system. When both
root sets are requested, define `R(x) = ∏(x−zero)/∏(x−pole)`. Reconstruct
the response as `gain × R(x)/R(x_ref)` using `x = exp(j 2π f T)` for sampled
studies or `x = j 2π f` for Padé studies and the reference frequency for
`x_ref`. This also works for nonzero transfers that vanish at DC and infinity.
A null reference indicates no suitable in-band sample.

Programmatic callers use `Engine::run_pz_study` or
`Engine::run_pz_study_with_abort` with the authored card and a
`rspice_core::analysis::pole_zero::PzMethod`.

## Standalone Verilog (`hdl run`)

Run these examples in [the fixture directory](tests/fixtures/cli_release).
The [self-test](tests/fixtures/cli_release/selftest.v) drives a wire high and
checks the sampled value. The direct and file-list forms elaborate the same
top module and use the same seed.

```sh
rspice hdl run --top selftest --include-dir . design.v selftest.v --seed 9 --summary -
rspice hdl run --top selftest -I . -f bench.f --seed 9 --vcd result.vcd
rspice hdl run --top tb clock.v --vcd clock.vcd --summary clock.json
rspice hdl run --top tb runaway.v --end-time 10n --timeout 5
```

These negative controls cover a failed comparison, a fatal check, a missing
module and a clock without a stop condition. Their expected exits are 3, 3,
65 and 124 respectively.

```sh
rspice hdl run --top selftest -I . -f bench.f +EXPECT=0 --report-format junit --report-file failed.xml
rspice hdl run --top tb fatal.v --summary -
rspice hdl run --top missing clock.v --summary -
rspice hdl run --top tb runaway.v --timeout 1 --summary -
```

* Supply `--top MODULE` and one or more sources. Each `-f LIST` or
  `--file-list LIST` inserts sources at that position. In a UTF-8 list,
  put one source path or nested list such as `-f "my ip/part.f"` on each
  line. Resolve paths relative to the file that contains them. RSpice
  preserves [order and repeated entries](tests/hdl_run/lists.rs). Put
  package sources before their importers. Blank lines and lines starting
  with `#` or `//` are ignored. Put other options and plusargs on the
  command line.
* The sources form one compilation unit with Verilog-2005 as the default.
  Files ending in `.sv` or `.svh` use SystemVerilog-2017 keywords for
  [RSpice's supported subset](../rspice-veriloga/README.md#digital-declarations-and-timing).
  Use `--systemverilog` to set these keywords for the whole unit, including
  `.v` files. Other headers inherit the including file's keyword set.
  Keyword changes end at the file boundary. Preprocessor definitions and
  timescales carry between sources.
  `-D NAME[=VALUE]` defines an HDL macro before preprocessing. Use
  `-I DIR` or `--include-dir DIR` for each include directory. The CLI
  searches those directories first, then `paths.veriloga_includes`,
  then source directories in input order. The working directory is a
  final fallback unless `--isolated` is set. A bare source name still declares its parent directory. Nested
  includes search the including header's directory first. The first
  matching `+ARG` wins. Netlist byte and line limits cover the ordered
  sources and file lists together. The dependency byte limit covers
  those files and all included headers.
* `--seed` sets the initial HDL random seed. The default is 0.
  `--hdl-delay-select min|typ|max`, `--hdl-path-delays yes|no` and
  `--hdl-timing-checks yes|no` default to `typ`, `yes` and `yes`.
* `--end-time SECONDS` includes events through the last design tick at or
  before the bound. The summary reports the final executed tick.
  `--timeout SECONDS` limits elapsed wall time. A free-running clock
  needs a stop condition or one of these limits.
* `--hdl-run-dir DIR` sets the directory for testbench file operations.
  The default is the working directory. `--hdl-unrestricted-io` allows
  writes outside it. Explicit report and VCD paths use the process working
  directory. A design with its own `$dump` tasks controls its trace files
  and cannot also request `--vcd FILE`.
* `--summary FILE` records completion, tick, seed, timing choices,
  diagnostic locations and counts. With `--summary -` design text goes to
  stderr. `--hdl-output-bytes` has the same diagnostic limit as `run`.
  Use `--report-format junit|tap --report-file FILE` for CI.
  A design's `$error` or `$fatal` fails verification even after the
  diagnostic limit. A `$stop` ends the batch. Compile errors and
  cancellation leave any prior VCD intact.
* File reports cover compilation and execution once preprocessing has
  identified the complete input graph. If loading or preprocessing fails
  or times out, `hdl_reports_skipped` explains why no requested files were
  replaced. Use `--summary -` for the current failure. Invalid arguments,
  configuration errors and conflicting paths can fail before any summary.
  Always check the exit status and match the current run ID.

For a Verilog-A model use `compile-va`. For a circuit with both analog
and digital components, use `run` with a SPICE deck.

## Verilog-A models (`compile-va`)

`rspice compile-va MODEL.va` checks the selected Verilog-A/AMS module
and prints its interface unless `--quiet` is set. For each public
parameter, the table shows the type, declared default or expression, and
range such as `[0:10] exclude 5`.

| Option | Effect |
| :--- | :--- |
| `-o`, `--output FILE` | Write a versioned `rspice.compile_va` JSON interface, including port directions, disciplines, domains and indices, public parameters, internal nodes, limiting mode and diagnostics |
| `--backend native` | Require a native executable with default parameters. Success adds `qualified_backend` to the JSON. |
| `--limexp MODE` | Use `strict` for the converged exponential (default) or `legacy` for its tangent above 80 |
| `--discipline-resolution MODE` | Choose `basic` (default) or `detail` before converter insertion |
| `-I`, `--include DIR` | Add a header search directory (repeatable) |
| `-D`, `--define NAME[=VALUE]` | Define a macro, empty by default (repeatable) |
| `-U`, `--undefine NAME` | Remove a predefined macro before applying definitions (repeatable) |
| `--module NAME` | Select a module in a multi-module source |
| `--detailed` | Print per-branch stamp and Jacobian entry counts |
| `--show-usage` | Print deck cards with the selected options and one node per bus bit in declaration order. The active instance leaves parameters unset to preserve `$param_given`. A numeric override, when available, appears in a comment. |

[The JSON interface](tests/compile_va.rs) uses schema 3 for simple bounds
and schema 4 when a parameter has an interval set. A dependent default has
`default: null` and its source in `default_expression`. Simple bounds use
`min` and `max` with `_exclusive` flags and `_expression` fields for dependent
bounds. Read `exclude` for individual exclusions and, in schema 4, `intervals`
for included and excluded intervals.

For HDL headers, `compile-va`, `check` and `run` look beside the including
file, then in `-I` directories in order relative to the working directory,
then in `paths.veriloga_includes` relative to the config file and finally
in the built-in headers. An unreadable entry or broken link stops the search.
On `check` and `run`, `-D` sets a SPICE parameter. Use the `define=` and
`undef=` options on the HDL source card for macros.

Run the [bus example](../../README.md#verilog-ams) to check the connected
circuit. [Compiler diagnostics](tests/veriloga_diagnostics.rs) identify
the original file, line and column after include and macro expansion.
With `--error-format json`, `error.diagnostics` carries the code, phase and
UTF-8 byte range. The `[resources]` source, dependency and include-depth
budgets apply, and Ctrl-C cancels compilation.

### Checking an ideal relay

Save this module as `relay.vams`. Each call to `sample_pin` writes and
reads its own local array. The voltage contribution closes a switch
between `p` and ground when the control voltage exceeds 0.5 V.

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

On a host built with native JIT support, run these commands. Omit
`--backend native` for a front-end check on other hosts.

```sh
rspice compile-va relay.vams --backend native --show-usage
rspice check relay.cir
rspice run relay.cir --no-store -f csv -o relay.csv
```

At `VG=0`, the branch is open. In `relay.csv`, `V(P)` should read 5 V
and `I(V1)` should read 0 A. At `VG=1`, the zero-volt contribution
shorts the branch. Expect 0 V at `p` and −5 mA into the positive
terminal of `V1`. The run summary names the backend used for the solve.

## Health and capabilities

`rspice health` is a deployment probe. The default `--mode readiness` validates
the effective configuration and runs a small built-in circuit through parsing,
construction, matrix assembly and a DC solve, with no filesystem or network
I/O. `--mode liveness` skips that workload, so a deliberately narrow admission
policy cannot make the process look dead. `--json` prints a versioned document
with `status`, `ready`, the probe duration, build and runtime identity,
per-check verdicts and the `run_id`.

`rspice capabilities` reports, for every canonical analysis kind, whether this
CLI executes it, whether the control-script host runs it and which typed result
family it maps to, followed by the workflows the CLI does not offer. `--json`
prints the `rspice.capabilities` document, also under `--quiet`, without
reading a netlist; it adds the result-document schema and version, the format
names and the build identity. `commands` lists the commands exposed by Clap.
`generated_veriloga_catalog` identifies the build feature and
`generated_veriloga_models.names` lists the registered model names.
`study.input_versions` lists accepted input versions. `study.input_version`,
`study.result_version` and `study.summary_version` identify the latest
independent JSON contracts. See `study.axes`, `study.model_bindings` and
`study.export_analyses` for the supported subsets. `workflows` distinguishes sampled
`pz-study` support from the approximate `delay-pade` method. Circuit
admission and numerical qualification still depend on the deck.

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

## Observability

Logging uses `--log-level` first, then debug logging for `--verbose`, then
`RUST_LOG`, and finally `warn`. `RUST_LOG` supports module directives and
message regexes, such as `rspice=info/Loading`. `RUST_LOG_STYLE` accepts `auto`,
`always` or `never`; JSON logs never carry terminal colour codes. An invalid
active logging setting exits 78. `--quiet` skips logging and its environment
settings.

`rspice --version` reports the version, build target, profile and exact source
commit; the same commit appears in health documents, fatal diagnostics and run
summaries, so an installed binary can be traced to its release. The commit is
read from `git rev-parse HEAD` at build time; set `RSPICE_BUILD_COMMIT` to a
full 40-character hash to stamp it when building from a source archive.

Every JSON document the CLI writes, from `health`, a fatal diagnostic,
`--summary` or `--log-format json`, carries the process `run_id`, so one run's
logs, failure and summary can be correlated afterwards. The documents below
also carry the tool identity, a `schema` name and `schema_version` 1, except
`rspice.compile_va`, which is at version 3 (a parameter's `default` is a string
for a string parameter and `null` for a default computed from other
parameters, and `ports` describes each header port):

| Schema | Written by |
| :--- | :--- |
| `rspice.check` | `check --json` |
| `rspice.info` | `info --json` |
| `rspice.comparison` | `compare --json` |
| `rspice.compile_va` | `compile-va -o` |
| `rspice.run.plan` | `run --dry-run` |
| `rspice.hdl.summary` | `hdl run --summary` |
| `rspice.campaign` | `campaign --out-dir DIR` writes `DIR/campaign.json` |
| `rspice.capabilities` | `capabilities --json` |
| `rspice.measurements` | `run --meas-file` in JSON |
| `rspice.diagnostic` | Nonfatal stderr diagnostics under `--error-format json` |
| `rspice.study.check`, `rspice.study.plan`, `rspice.study.run` | `study check`, `plan` and `run` with `--json` |
| `rspice.study.progress` | `study run --progress-json`, on stderr |
| `rspice.study.results` | `study run -o` or one axis point |
| `rspice.study.index` | `study run -o` with an axis |

`--error-format json` writes the fatal diagnostic (`schema_version: 2`) with a
stable code and category, retry policy, exit code, the failing analysis and
run-coordinate IDs, the deck path and line, the refused capability token, and
numeric resource or convergence details (an allocation the machine refused
gives its size as `bytes`); it also covers argument-parsing and
timeout failures. `check --json`, `compare --json` and `run --summary -`
reserve stdout for one JSON document without needing `--quiet`.

The [run summary schema](schemas/run-summary-v7.schema.json) is at version 7.
When migrating from version 6, use `doc["accepted"]` for the CI verdict.
The top-level `passed` retains that meaning. Each run now includes all its
checks in `passed`, including failed assertions and HDL errors. Inspect
`raw_passed` at the top level and `passed` per run for the verdict before
waivers. A waiver can make a failed run acceptable. The `waivers` object
counts affected measurements and analyses. Each run reports its `accepted`
verdict, `waived_measurements`, `waived_nonfinite_analyses`, planned and
observed `analyses`, and any missing work. Each failed run's `error_details`
carries the same fields as the error diagnostic, including `bytes`.

Measurement, assertion and HDL records include a `source` with analysis
identity and occurrence. `assertions` records the card's file, line, level
and each violation's interval and extreme. `hdl_diagnostics` records severity,
text, time, scope, file and line. Measurements have a `unit` when known and
a `classification` of `measured` for an observation with no limit, `verified`
for a passed authored limit, or `failed`. Check `counts.measured` and
`counts.verified` separately when requiring spec coverage.

The measurement JSON contract (version 1) also includes these classifications,
counts, units and verdicts. The CSV keeps its first 16 columns and appends
`analysis_id,occurrence,classification,unit,waived,run_accepted,run_id`.
Match the summary's `run_id` with the measurement file, the JUnit root
attribute or the TAP `# run_id` comment before consuming prior results.
JUnit test case classes identify repeated checks separately.

### Publication and interruption

A run stages timing files, the HDL transcript, JUnit or TAP, and measurements
before publishing a file summary last. With `--summary -`, stdout receives
the final JSON only after all required files commit. A failed report write or
disconnected receipt pipe causes rollback of this group. Check the exit code
even when an older successful file exists. On failure, match the current
`--error-format json` diagnostic's `run_id` before using any file.

Each file is staged beside its destination. Readers can observe intermediate
states across filesystems. A process kill or a failed rollback can leave
partial publication. Check the diagnostic for recovery paths. Completed
solver results, checkpoints and stores have separate publication boundaries.
A stream can retain bytes written before a pipe failed.

Timeout or Ctrl-C during execution takes precedence over errors it caused.
Otherwise the first simulation or verification failure determines the exit.
If a required report also fails, the fatal JSON keeps that first cause and
includes `error.publication` with the report failure code, category, path,
exit code, message and independent outputs that may remain. Publication
failure alone exits 73 for a file commit or 74 for a write or pipe failure.
The first Ctrl-C asks for a cooperative stop. A second forces exit. The
deadline ends when the simulation verdict is fixed, before report publication.

### Streams and storage

Use `rspice run - -o - -f csv < circuit.cir > results.csv` in Bash to read
one deck from stdin and redirect the table. In PowerShell, use
`rspice run "my circuit.cir" -o - -f tsv > results.tsv`. A bare dash
selects the stream. Use `./-` for a file literally named `-`. A table sent
to stdout bypasses `output.output_directory` and has no sibling transcript or
persistent store. A simultaneous file summary lists the stream as `"-"`.

Only a single CSV or TSV table can use `-o -`. The CLI rejects control
scripts, axes, corners, multiple analyses, extra FFT files and variants
before they run. An operating point has a signal and a value per row.
For sampled tables, read the axis and columns from the header and check for
a final `# RSpiceTableLayoutV1` or `# RSpiceTableLayoutV2` record as described
under [Reserved columns](#reserved-columns). Always check the exit status
before accepting redirected data. A failed verification can leave a complete
table. A closed output pipe is an I/O failure.

`--summary -` reserves stdout for one JSON document and excludes `-o -`.
Use named files for `--report-file` and `--meas-file`. With `--error-format json`,
read stderr as one JSON object per line. This includes diagnostics, logs,
HDL text redirected from a reserved stdout, and a `rspice.timings` record
with its report under `timings` when `--timings -` is selected. A named
timing file contains the original `rspice-timings/1` document. Correlate the
records by `run_id`. On error the fatal diagnostic follows the other records.

A transient normally writes a private results store beside the output while
solving and keeps it as `<output stem>.rsr/`. Without a file output it uses
the system temporary directory. `--no-store` still needs working space.
The CLI estimates the minimum data space in bytes as
`ceil(max(1, span / max_step) × (slots + 1) × 8 × 1.035)`, with one double
per real-valued slot plus time. Its likely-size estimate uses the smaller
of the maximum step and a positive print step. Adaptive steps, events and
metadata can increase this cost. Budget separately for the final waveform,
staging files, previous files and any checkpoints. The summary's `stores`
array reports retained paths, rows, events, bytes, digest and stop reason.

A monitored run pauses at the 2 GiB reserve and resumes when space is
available. Use `--timeout` to bound the wait in CI. If storage fills and
the run stops with exit 86, `error.path` in the JSON diagnostic identifies
the partial store when one was retained. A later run cleans up abandoned
private stores when it can take their locks. Use
`convert` to recover a readable prefix from a damaged store. The
`results_store_unverified` warning means it cannot establish completeness.
A checkpoint saves the state for resuming the solver. A compatible retained
store beside the same output allows `--resume` to append there. A run with
`--no-store` or `-o -` starts its new output at the checkpoint.

## Configuration file

For a reproducible CI job, use `rspice --isolated --shipped-limits --config ci.toml run amp.cir`.
The configuration file is optional. Isolation ignores `RSPICE_*`, `NGSPICE_INPUT_DIR`,
`RAYON_NUM_THREADS` and `RUST_LOG` before initializing configuration, model
discovery or solver workers. A relative `.include`, `.lib` or `.hdl` searches
the directory of the file that declared it, then explicit `-I` and configuration
roots. A nested include no longer falls back to the top deck's directory, the
working directory or nearby `lib` and `models` folders. For stdin the working
directory is the root. Absolute paths and explicit relative paths still work.
Isolation does not sandbox file access. Resource limits still reflect the host
unless you request shipped limits.
Study preparation follows the same rule for relative includes and library
files. Add any needed lookup directories to the study's
`circuit.include_search_paths` or the explicit configuration.

Configuration merges, in increasing priority: built-in defaults, the user
file, the project file `./.rspicerc`, environment variables, and command-line
flags. The user file is `rspice/config.toml` in the platform configuration
directory (`$XDG_CONFIG_HOME` or `~/.config` on Linux,
`~/Library/Application Support` on macOS, `%APPDATA%` on Windows), falling back
to `~/.rspicerc`. `--config FILE` replaces the user and project files with that
one file. Only an absent default file is skipped; an unreadable file or a broken
symlink fails with its path and the filesystem reason. Scalar keys override the
layer below, while the `[paths]` lists accumulate, so a project file adds search
directories rather than discarding the user's. For simulation settings, a
deck's `.OPTIONS` sit between the configuration and the command line.

Files are TOML. Unknown keys are rejected rather than ignored, and values are
validated on load (positive tolerances and timesteps,
`min_timestep <= max_timestep`, known enum names), so a bad file or environment
override exits 78 naming the key. The example uses the simulation and output
defaults and explicitly selects the shipped resource limits. Omit the
`[resources]` section for automatic sizing based on machine memory.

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

The configured `convergence_mode` is the base convergence policy for `run`,
`check` and `health`; a deck's `.OPTIONS` convergence controls refine it, and
`run --convergence` replaces both.

`[resources]` applies to every command that reads a deck, a study or a result
file, including stdin, include expansion, `.ALTER` and `.DATA` materialization,
derived corner and S-parameter decks, circuit construction and result
retention; the worker ceiling also bounds `-j 0`. Retained measurement and
report records count against `max_result_values` across every step, variant,
corner and control dataset, and exceeding it exits 75 even with
`--allow-failed-meas`.

`max_external_data_values` limits each entire result input before selecting
sections, columns or a range. Count one value per real cell, including each
coordinate, and two per complex cell. Container readers also account for
encoded values in other sections and typed metadata. A transient store counts
its complete projected table, excluding private reconstruction slots such as
step size. Each event column counts at least as many values as its recorded
changes. Streaming can reduce the values held in memory under
`max_result_values` without reducing the input count.

For selected comparisons of ordinary real time or frequency tables, the CSV,
TSV and single-plot binary RAW readers validate every cell and keep samples
only for the requested probes and scale. One probe on equal grids compares
in blocks of 8,192 rows. Interpolation and multiple probes retain the selected
series. Typed evidence, unusual layouts, approvals and container selections
use the complete result reader.

On a workstation the limits on a deck's size start sized to the machine's
memory, as the desktop app sizes them: its bytes and lines, the files it
includes and the data files it reads, its devices, nodes and unknowns, and the
values a result keeps, each at what one unit of it costs a run. A deck runs if
the machine can hold it, as in Spectre, HSPICE or ngspice. The limits that are
not about size (include and hierarchy depth, workers, batch runs) start as the
engine ships them. The values above are the engine's shipped limits, which
`--shipped-limits`, `RSPICE_SHIPPED_LIMITS=1` or `shipped_limits = true`
restore: a service with a fixed CPU or memory budget starts from them and
lowers the ceilings it needs to. Each key overrides its own limit either way.

Environment variable overrides:

| Variable | Effect |
| :--- | :--- |
| `RSPICE_TEMPERATURE` | Default simulation temperature (Celsius) |
| `RSPICE_OUTPUT_FORMAT` | Default output format |
| `RSPICE_INCLUDE_PATH` | Include search paths, platform path separator (`;` on Windows, `:` elsewhere) |
| `RSPICE_LIBRARY_PATH` | Model library paths, platform path separator |
| `RSPICE_MAX_<RESOURCE>` | Override any `[resources]` key in uppercase, for example `RSPICE_MAX_BATCH_RUNS` or `RSPICE_MAX_NETLIST_BYTES` |
| `RSPICE_SHIPPED_LIMITS` | `1` starts the resource limits from the engine's shipped ones rather than this machine's memory, as `--shipped-limits` does |

## Exit Codes

Use the process exit code to gate CI. For `run`, require exit 0 and
`raw_passed=true` in the current summary if all checks must pass without
waivers. A successful `--dry-run` confirms preparation only. For a nonzero
exit, read `error.category` in the `--error-format json` diagnostic.
[Publication and interruption](#publication-and-interruption) describes
how the CLI reports simultaneous failures.

| Code | Category | Meaning |
| :--- | :--- | :--- |
| 0 | — | Command succeeded under the selected policy, including any applicable waivers |
| 1 | `compilation`, `conversion` | A failure with no engine category: Verilog-A compile failure, result-format conversion failure |
| 2 | `usage` | Usage error (invalid arguments, or warnings under `check --strict`) |
| 3 | `verification` | Unwaived measurement failure, missing required evidence, failed or unevaluable assertion, HDL `$error` or `$fatal`, failed energy checksum or comparison mismatch |
| 65 | `netlist` | Invalid authored input: netlist parse failure, singular topology from `check` |
| 66 | `input_not_found` | Input file not found |
| 69 | `capability` | The deck is well formed and this build does not execute it: an unsupported analysis/device combination, model family, or netlist construct |
| 70 | `internal` | Internal error |
| 73 | `output_commit` | A required artifact could not be published. Check the diagnostic for recovery paths. |
| 74 | `io` | I/O error outside a publication transaction (input read or console output failure) |
| 75 | `resource_limit` | A configured resource budget was exceeded; the same workload succeeds under a larger budget |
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

Codes 65–78 follow `sysexits.h`. Codes 80–86 cover RSpice-specific failures.

## CI integration

With `--report-format junit`, each run has a suite whose `simulation`
case reflects the run's `accepted` verdict. With `--report-format tap`,
the first case for each run gives the same verdict under the run name.
Both formats then list individual cases for
measurement rows (including each continuous record), assertions, energy
checksums, retained HDL diagnostics, missing evidence and analyses with
waived non-finite results. If the HDL output limit hides errors or fatals,
one additional case reports the omitted failures for that run.

A failed check can fail both its own case and the run case. Waived cases
record the option and reason in JUnit `<system-out>` or a TAP comment.
JUnit counts no failure for that case and TAP marks it `ok`. Use
`--summary` to inspect the original verdicts and waiver counts.

This Bash pipeline stops at the first failed step.

```bash
set -e

# 1. Treat connectivity warnings as failures (exit 2)
rspice check circuit.sp --connectivity --strict

# 2. Enforce the default checks and a 600-second time limit
rspice run circuit.sp -q -o results.csv -f csv --timeout 600 \
        --summary summary.json --report-format junit --report-file junit.xml

# 3. Verify against the golden reference (mismatches exit 3)
rspice compare results.csv golden.csv --abstol 1e-9
```

Keep [golden approval](#comparing-results-compare) separate from this job.

Licensed under the [RSpice License](../../LICENSE).
