# Dialect selection and reproducible runs

A profile specifies how to read a SPICE source. For example, a B source
can describe a square in one language and XOR in another. The two circuits
have different DC values and small-signal gains. The [measured operator
table](spice-expression-compatibility.md) records the versions and contexts
that were checked.

## Choosing an input profile

The root order is an explicit caller selection, then the root deck's
`.options rspice_dialect=...`, then `rspice`. Spelling is case insensitive.
`best` and `BEST_AVAILABLE` map to `rspice`. An included source inherits
its parent's settings unless it declares its own. A local declaration
ends on return to the parent. An override on the command line changes
the root and leaves explicit library declarations in place. Conflicting
declarations within one source are errors.

| Input profile | Scope of support |
| --- | --- |
| `rspice` | Native grammar and source defaults |
| `ngspice` | Includes context-dependent `pwr` and numeric suffix handling |
| `xyce` | Includes caret XOR, base-ten `log`, analysis cards and measurement rules |
| `ltspice` | Partial. Selected operators, functions and independent source defaults |
| `qspice` | Partial. Independent source defaults, power grouping and magnitude `pwr` |

Support is specific to the card and analysis. In particular the QSPICE
column in the measured table records external observations. It does
not guarantee matching behavior for every QSPICE expression. No PSpice
selection is advertised. Spectre input and HSPICE plan expansion retain
their separate entry points.

Save this as `square.cir`.

```spice
* Two different readings of caret
V1 a 0 3
B1 portable 0 V={V(a)**2}
B2 sensitive 0 V={V(a)^2}
R1 portable 0 1k
R2 sensitive 0 1k
.op
.end
```

```text
rspice --isolated run square.cir --spice-dialect ltspice --solver-policy rspice -f csv -o -
rspice --isolated run square.cir --spice-dialect qspice --solver-policy rspice -f csv -o -
```

The portable output is 9 V in both runs. The other output is 0 V
under LTspice rules and 9 V under QSPICE rules.

## Keeping the numerical experiment fixed

RSpice uses its native solver for every input profile by default.
`--solver-policy rspice` makes this explicit. Use `--solver-policy ngspice`
or `--solver-policy xyce` to study an alternative set of algorithms.
The engine equivalent is `SimulationConfig::with_numerical_policy`.
These settings cover matrix arithmetic, nonlinear solution, transient
control and periodic algorithms. They do not change the SPICE grammar.

The same resolved experiment on the same build and deterministic backend
should give identical samples under any input profile. A different
simulator may take other steps, approximate different device laws or
stop Newton iterations at a different residual. Check physical quantities,
convergence with tighter controls and known analytical results. The
[comparison cases](../tools/rspice-conformance/testdata/solver-policies/README.md)
track vendor agreement separately. A convergence failure still requires
investigation.

* If `.tran` omits its maximum step, the native controller uses
  `TSTOP / 1024` for all input profiles. An explicit positive ceiling
  within the run duration wins. The selected controller can impose
  additional limits.
* General `--reltol` overrides the deck's general RELTOL. Specific
  `TIMEINT RELTOL` and `NONLIN-TRAN RELTOL` retain precedence for the
  local error and nonlinear iteration respectively. `--abstol` is a
  branch current in amperes. Use `--voltage-abstol` for volts.
* Iteration-based step control or minimum
  breakpoint spans can select the OneStep controller. Weighted
  nonlinear tests can select the Xyce transient Newton algorithm.
  A general tolerance change leaves these choices alone.
* `--hdl-event-rounding nearest` is the default for XSPICE events
  entering the HDL scheduler. `floor` reproduces the measured ngspice
  bridge convention. A 20.6 ns event delivered to a module with 1 ns
  precision arrives at tick 21 or tick 20 respectively.
* Use `--summary run.json`. Under `reproducibility.settings` each entry
  has `input_profile` for source provenance, `numerics.policy` for the
  selected algorithms, `numerics.transient` for effective controllers
  and tolerances, and `hdl.event_rounding` for the bridge rule.

## Model and output changes

Native thermal-voltage calculations and Verilog-A `$vt` use the SI
values of k and q. Explicit model equations such as VBIC retain their
specified constants. Regenerate older transient and harmonic balance
checkpoints after upgrading. Compare vendor measurements at matched
thermal voltage when testing the same junction equation.

Classic MOS levels 1 through 3 use the same current law by default.
The engine exposes `SimulationConfig::classic_mos_model` for direct
comparisons to archived Spice3 and Xyce models. Geometry defaults can
still depend on the model card and its source.

Noise referred to an input uses the gain from a unit excitation at that
input. Other AC drives are suppressed for that gain calculation. The AC
observations retain every authored excitation. The engine can explicitly
select `NoiseReference::AcOutput` for the full differential AC response
or `MosNoiseModel::FixedCurrent` for the fixed drain-current noise law.
The default MOS noise calculation honors `NLEV`. Neither convention
depends on the solver policy. The run summary records both choices.

Grant write access to an existing directory with `--deck-output-dir`
for control redirects, `.WAVE` or `.SAVEBIAS`. Add `--replace-deck-files`
only when existing targets may be replaced or appended to. Use a fresh
`--xyce-output-dir` for Xyce sidecars. Keep both sets of destinations
separate from netlist inputs. Ordinary HB CSV output uses peak phasors.
Use `--hb-two-sided` for half-amplitude positive and negative bins.

## Current limits

* Some mixed-library waveforms have incompatible implicit time bases.
  Supply explicit timings when the reader reports this. A study that
  would lose a library override in a standalone snapshot reports the
  file and line. Ordinary runs retain the source boundaries.
* A statistics request, seed and source defaults are separate inputs.
  Check the summary when importing a project with existing
  `rspice_source`, `rspice_exp_repeat` or `rspice_statistics` markers.
* The arithmetic of a common model and the choice of a model are
  distinct checks. In particular, diode breakdown and bipolar charge
  equations, implicit source timing and initial conditions can depend
  on interpretation. These mappings still need independent checks. Run
  `python tools/ci/check_dialect_boundary.py --inventory` for the current
  review list. The CI check guards the converted paths.
