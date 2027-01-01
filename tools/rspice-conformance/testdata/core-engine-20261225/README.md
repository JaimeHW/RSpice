# Core SPICE regressions

The [CLI replay](replay.py) checks every circuit in [cases.txt](cases.txt)
for a numerical result or a specific diagnostic. The [benchmark](bench.py)
checks capacitor chains, DC sweeps, burst and continuous carriers, and
model lookup with different declaration orders.

## Behavior changes

* A DC operating point, a reused sweep point and a restarted sweep point must agree on the neutral charge of an isolated capacitive divider. Feedback that moves a load must satisfy its electrical equations after charge settlement. A failed physical check or an unsupported constrained solve produces a diagnostic. An unrelated floating component no longer justifies loading a grounded high-impedance net.
* In native mode `I(R1)` on a resistor with a bypass measures current at its external lead. A 1 kΩ part with a 1 kΩ parallel loss at 1 V draws 2 mA. The resistor itself dissipates 1 mW. The separately named intrinsic branch, where exposed, is `I(R1.__INTERNAL)`. Noise and multiplicity follow the resolved owner, including selected model bins, instance overrides and parasitic components.
* Parasitic `RSER`, `RPAR`, `CPAR` and `LSER` values must be finite and nonnegative after parameter evaluation. Zero disables that parasitic.
* Native `X` cards use `M` for parallel copies unless the subcircuit declares a parameter named `M`. An enclosing multiplier leaves that parameter intact. Xyce reserves `M` for copies, while LTspice and QSPICE imports leave it as a parameter. Multipliers must be finite and positive. Fractional values work for scalable circuits. Devices requiring separate state, such as switches, require whole copies. Each local current control reads one copy, and a DC sweep of a source drives all its copies.
* Native resistor noise treats `TEMP` as an absolute Celsius temperature. With no override it uses the ambient temperature plus `DTEMP`. The nominal temperature still sets parameter scaling. Explicit ngspice compatibility retains the historical nominal-temperature offset. The Xyce policy is unchanged.
* VDMOS `RDS` models drain-to-source leakage without an independent thermal noise contribution, as in LTspice and QSPICE. Use a separate resistor to model a noisy shunt.
* Swept transfer uses a unit drive on the authored input. For a current source with `M=4` into 1 kΩ, the swept gain is 4,000 Ω. Conventional DC input impedance and the unit-current noise reference still use the total port current. Explicit AC-output referral follows the full authored AC response.
* Zero AC resistance uses a short-circuit equation and preserves the DC resistance. Self-heating and open-DC forms that cannot represent that AC short are diagnosed in frequency-domain analyses. Source multiplication overflow and unresolved sweep sources fail before publication.
* Default native adaptive trapezoidal integration limits phase loss on smooth linear LC trajectories. This increases work on long, undamped oscillations. Use `.options reltol=1e-6 trtol=1` for the tighter profile. The separate 100-cycle tests enforce maximum phase errors of 0.10 and 0.05 radians, endpoint errors of 10 and 2 mV, and 0.1% energy error. Neither a good endpoint nor conserved energy alone is sufficient.
* Local stimulus timing resolves both EXP edges, AM and SFFM carriers, and signed frequencies. A finite SIN burst releases its carrier step limit at the last cycle. Other sources and integration tolerances still constrain the step.
* Flat DC exports can project direct voltage saves. Indexed APIs retain the circuit layout. Whole-result consumers, device expressions, sensitive metadata and bias snapshots use the more general path. Sparse charge elimination bounds passive island storage. A coupled nonsymmetric feedback solve conservatively checks worst-case factor fill against the configured resource limit.

## Reproducing the checks

Use Python 3.10 or later and run from the repository root. On Windows, append
`.exe` to the CLI paths. Use the same build features for paired comparisons.

~~~sh
cargo build --locked --release -p rspice-cli
cargo test --locked -p rspice-matrix --lib
cargo test --locked -p rspice-conformance --features veriloga-native --test core_engine --test core_engine_20261220 --test core_engine_20261225
suite=tools/rspice-conformance/testdata/core-engine-20261225
python3 "$suite/test_replay.py"
python3 "$suite/replay.py" target/release/rspice --keep target/core-evidence
python3 "$suite/bench.py" target/release/rspice --runs 5
~~~

Use a new directory for `--keep`. The replay saves each deck, stdout, stderr
and any CSV output. It writes a TSV summary to stdout and exits 1 if a check
fails. The [replay tests](test_replay.py) check the harness without the CLI.

The benchmark prepares inputs once, excludes the warm-up and reverses
circuit order between rounds. `--fresh-inputs` recreates each deck just
before launch, which can add file-open latency on Windows. Keep the input
mode fixed across builds. Timing includes startup and CSV export. Windows
also reports peak process working set. Compare changes in peak memory with
size, the medians for both model orders and the accepted-point counts for
burst and continuous carriers. Keep wall-clock thresholds off shared runners.
