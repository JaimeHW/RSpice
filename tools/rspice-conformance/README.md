# rspice-conformance

The regression suites that validate RSpice against reference simulators. Each
suite discovers a vendored deck corpus, runs every deck through `rspice_core`,
and compares the result against a reference contract.

For controlled numerical comparisons, see the [solver policy trial](testdata/solver-policies/README.md).

## Why this is a separate crate

A conformance suite exists to answer one question: does the simulator a user
gets produce the right numbers? A suite that can reach into engine internals
cannot answer it: assertions on private state survive real numerical
regressions, because they never travel the path a user's deck takes. Living
outside `rspice-core` makes that a compiler-enforced property rather than a
convention: these suites see only the public API, so every assertion is made
through the same surface a frontend uses.

The dependency direction is one-way and is the whole point. This crate depends
on `rspice-core`; nothing a user installs may depend on this crate, which
`tools/ci/test_ci_configuration.py` asserts. `rspice-bench` is the deliberate
exception, a benchmark rig rather than a product, whose generated-stamp timing
harness consumes the hand-written Verilog-A suite.

## Suites, and what each one can actually prove

| Suite | Oracle | Strength |
| :--- | :--- | :--- |
| `suites::ngspice` | another simulator's published output | external conformance |
| `suites::xyce` | another simulator's published output | external conformance |
| `suites::gf180mcu` | per-case ngspice references over a released foundry PDK | external conformance on real process models |
| `suites::veriloga` | RSpice's own captured stamps plus a finite-difference oracle sharing no code with the chain rule under test | snapshot plus independent mathematics |
| `suites::verilog` | Icarus Verilog and Verilator, run live | two independent implementations diffed against each other *before* RSpice is involved |
| `suites::execution` | checked-in ngspice captures where available; explicit execution contracts otherwise | numerical comparison of declared outputs, or completion/refusal coverage |
| `suites::mixed` | per design: checked-in ngspice, Xyce and ngspice+`d_cosim`+Icarus references, RSpice on the held-digital (O5) deck, analytic expectations, live Icarus replay | measures against tolerances fixed in advance; every design × variant × analysis × route cell classified pass/refused/fail/wrong/unverified and held by `outcomes.tsv` |

For generated Verilog-A models, snapshot replay compares stamps with saved
references. `rspice-veriloga-golden audit` independently estimates
derivatives from finite differences of physical currents and stored
charges. It exits 1 for a mismatch or an evaluation error (`FAIL`), 3 for
significant unresolved derivatives alone (`GAP`), and 0 when neither
occurs. The [catalog tests](tests/veriloga_golden.rs)
check the expected one-sided slopes separately.

`suites::verilog` costs what a checked-in reference does not: with neither
oracle binary installed (the current state everywhere, CI included), it can
only check itself, and it says so loudly rather than passing quietly.

`suites::execution` distinguishes numerical comparisons from execution-only
coverage. Its decks differ from the other suites: reference decks are, by
construction, ones their authors could already simulate, while these are real
circuits reaching for whatever dialect corner they happened to need. Every
failure there is a named gap in ingestion, device coverage, or solver
robustness.

### Ordered control scripts

An execution-manifest `!control` marker requires `<deck>.control.json` and
`<deck>.control.oracle.json`. The contract declares each expected source line,
dataset name, and numerical probe. The oracle binds the expanded source and
contract, retains every captured coordinate and probe value, and records the
ngspice version and executable identity. Missing, reordered, additional, or
incomplete run coverage fails. Ordinary tests read these artifacts; they never
invoke ngspice.

The runner drives the shared control interpreter through assignments, loops,
source changes, analyses, and presentation-vector resolution. Plot rendering
is outside this headless contract. Decks without `!control` retain their
existing promoted-analysis coverage; those results do not qualify their full
scripts. The original BJT foreach and memristor examples use ordered execution.

The existing `rspice-ngspice-oracle-capture --update` command recognizes the
marker and captures each occurrence through ngspice's own control interpreter.
It inserts raw writes and occurrence markers after the original analysis
commands. The version-1 contract explicitly selects `CSNUMPREC=17`: ngspice's
default six-digit `$&variable` substitution otherwise rounds analysis arguments
before execution. This preserves binary64 scalar precision without changing
the authored expressions, circuit, model, convergence tolerances, or comparison
budgets. Binary raw output avoids text rounding. Old promoted `.oracle.out`
artifacts remain separate from the ordered-run references.

`run` is captured when the deck declares exactly one OP, AC, or transient
analysis. A transient control case may use `!measures` with its gates sidecar.
Multiple-analysis `run` and multi-occurrence measure sidecars require distinct
reference identities and currently fail explicitly.

An unforced oscillator starting at a metastable DC operating point has no
specified startup disturbance. The original `various/ro_17_4.cir` therefore
retains its full 5 ns execution and native reference as **characterization**,
with `oracle_compared=false`. Its contract states the reason and names a
required numerical companion. Finite complete output, run identity, final
time, declared probes, and presentation resolution are still checked. The old
startup thresholds remain verbatim in `.startup-characterization.tsv`; they
are historical diagnostics, not a passing numerical gate.

`ro_17_4_startup.cir` preserves every original device, model and control command,
adds `.ic v(18)=1`, and runs 30 ns with a 20 ps maximum step. It compares the first
startup crossings and settled period/rail amplitude over 20–30 ns against a
separate native ngspice reference. Period and rail tolerances are unchanged;
startup crossings allow one maximum timestep. No solver startup perturbation
is inserted. The source relation and distinct coverage counts are regression
checked. Xyce 7.10 supports explicit initial conditions too, but substitutes
BSIM4 4.6.1 for this deck's 4.5.0, so it is not this case's numerical oracle.

## Corpora

Deck corpora are vendored at the workspace root, not inside this crate:
`tests/ngspice/`, `tests/xyce/`, `tests/gf180mcu/`, `tests/iscas85/`,
`tests/paranoia/`, `tests/verilog/`, and `tests/mixed-corpus/`. They are shared data with their own
licensing and provenance, and they outlive any one runner. Each carries an
`RSPICE-VENDORING.md` recording what was trimmed and why. `tests/paranoia/`'s
in particular records third-party proprietary device models that upstream
redistributes and RSpice must not.

## Process isolation

A deck that panics, hangs, or overflows its stack must not take the suite down
with it, so the integration tests spawn one child process per deck. The child is
the `rspice-ngspice-case-runner` binary; the parent decodes a result file it
writes, and a missing or unparsable result file is how the parent detects a
crash.

## Binaries

| Binary | Purpose |
| :--- | :--- |
| `rspice-ngspice-case-runner` | Per-deck child process for the ngspice suite |
| `rspice-ngspice-oracle-capture` | Capture ngspice reference output for a case |
| `rspice-xyce-case-runner` | Per-deck child process for the Xyce suite |
| `rspice-veriloga-golden` | Golden capture, replay, and derivative audit for generated models |
| `rspice-ivtest` | Live Icarus regression tests for Verilog, Verilog-AMS (`--ams`) and the SystemVerilog subset (`--sv`) |
| `rspice-mixed-corpus` | The mixed-signal corpus: `run` (classify and ratchet `outcomes.tsv`, `--record` to rewrite), `case` (the per-cell child, through `rspice-simulation`'s headless execution), `capture` (oracle references), `probe a\|b\|c` |

## Checking external SystemVerilog tests

Point `RSPICE_IVTEST_DIR` at the `ivtest` directory of an Icarus v13_0
checkout. Put that release's `iverilog` and `vvp` on PATH or set
`RSPICE_IVERILOG_EXE` and `RSPICE_VVP_EXE`.

```text
rspice-ivtest select --sv
rspice-ivtest oracle --sv
rspice-ivtest run --sv --only br_gh1143a
```

`select --sv` lists each candidate, exclusion and language flag.
Only explicit `-g2005-sv`, `-g2009` and `-g2012` cases with matching
runtime options run. A Verilog identifier like `bit` cannot select SV.
`run --sv` first requires a passing live Icarus run with each test's
original flags, then checks the same expectations under RSpice's
1800-2017 subset. Omit `--only` to check all selected tests. Unsupported
forms fail the run. Compile-error cases are reported separately. A rejection
without a reviewed 2017 diagnostic and location fails as unverified. For
example, `br_gh1143e` expects Icarus to reject in 2009 a loop that the
2012 test `br_gh1143a` accepts.
This mode never records outcomes or changes the Verilog or AMS manifests.

## Features

`default = ["circuit-suites", "verilog-digital", "mixed-corpus"]`. `mixed-corpus`
adds `rspice-simulation`, whose headless preparation and runner execute the
corpus cases as the application does; `veriloga-native` builds the corpus's
native (JIT) route. Verilog-A tooling depends on
this crate with `default-features = false` so it can reuse the generated-model
oracle and benchmark harness without compiling the ngspice/Xyce runners or their
corpora.

`circuit-suites` selects exactly the generated capabilities an admitted deck
needs: the canonical VBIC three-terminal, external-thermal, and four-terminal
artifacts plus their shared noise runtime, `diode-cmc`, `bsimsoi-va`, and
`juncap200`, keeping the authoritative default census honest without pulling in
the whole compact-model catalog.

**Every `rspice-core` feature a suite branches on is re-declared and forwarded
here.** An undeclared `feature = "x"` evaluates to `false`, so the suite would
take the "unsupported" branch and pass vacuously even when the models *were*
compiled in. A conformance suite that quietly skips cases is the one outcome it
must never have, so CI asserts the forwarding is complete.

## Running

```text
cargo test -p rspice-conformance --release
cargo test -p rspice-conformance --release --test ngspice_regression
cargo test -p rspice-conformance --no-default-features --features veriloga-builtins-models --test veriloga_golden
cargo run --release -p rspice-conformance --bin rspice-mixed-corpus -- run --design C5
cargo run --release -p rspice-conformance --features veriloga-native --bin rspice-mixed-corpus -- run --record
```

Release is not optional advice: these suites run thousands of decks, and the
debug profile costs five to ten times as much on the IR passes.

`rspice-mixed-corpus run` rejects unknown or repeated design selections,
named designs with no matching cells, and empty shards before starting any
simulations. Ordinary runs compare against the recorded outcomes. For cells
that must pass, use `--strict` to require a live simulation, matching route,
revision and analysis, and a passing comparison for every declared quantity.
Pin the exact `id:oracle` set for one cell with `--expect-quantity` to catch
removals or substitutions in its tolerance file.

```text
rspice-mixed-corpus run --design C8 --variant sv --analysis tran --expect-route interp --strict --expect-quantity ovs:O6,codes:O6,xab:O7,sv_clock:O6,sv_biquad:O6,sv_codes:O6,sv_plateaus:O6
```

For the seven negative controls, `--strict` requires the declared refusal
at its original instance and stage, including any prerequisite analyses.
Use ordinary runs for perturbation, recording or external comparisons.
With `--producer`, adding `--expect-route` also checks the
returned metadata and observation shape. Replaying a case cannot qualify live
execution. The Verilog host marker identifies the discrete engine only.
The runner records the full Git commit at build time. For source archives,
set `RSPICE_GIT_REV` to the 40-character source commit when building.
An unknown revision cannot qualify. Leave `--expect-route` off exploratory
replays from a different revision.

`rspice-mixed-corpus run` and `capture` take `--jobs N`, the most cells (or
oracle captures) running at once. The default is one per hardware thread.
O2 captures stay serial because the references of one variant build
the same Verilog image beside their deck. Reports and
`outcomes.tsv` are assembled in declared order, so they are the same for any
N. Cells start slowest first, by their last wall time on the machine (kept
per route in the temp directory). Each `--record` rewrites a design's `outcomes.tsv` under an exclusive lock
on the file itself, so the interpreter and native builds can record the same
design at once. A recorded detail names files relative to its design (or to
the corpus root), so a re-record on another machine or worktree leaves the
table unchanged.

Licensed under the [RSpice License](../../LICENSE).
