# Reviewing the Icarus selection

Use the [nightly job](../../.github/workflows/nightly-qualification.yml) with Icarus v13_0
and its matching `ivtest` tree. Set `RSPICE_IVTEST_DIR` to that tree. Run
`rspice-ivtest oracle` and `rspice-ivtest run`, then repeat both with
`--ams`. The latter selects the 12 `-gverilog-ams` rows. They are still
excluded from the [base manifest](ivtest-manifest.tsv). The
[separate manifest](ivtest-ams-manifest.tsv) has 11 executing examples
and one expected duplicate-declaration error. These exercise a digital
language mode and give no evidence about analog solver accuracy.

The base run uses IEEE 1364-2005 keywords. The AMS run keeps Verilog-AMS
keywords and mathematical functions. Both explicitly enable the
[runner's Icarus extensions](../../tools/rspice-conformance/src/suites/verilog/ivtest/runner.rs),
including selected procedural overrides. Plain Verilog also permits
a redundant routine terminator in this mode.

The 2,117 base rows include 356 exclusions. Of 1,761 selected rows,
**1,652 pass**. This comprises 1,153 self-checking programs, 309 gold
comparisons, 18 compile-only checks and 172 expected language errors.
The other rows comprise six failures, 67 refusals, 20 deviations and
16 order-sensitive results.

The first review preserved 1,550 passes and added 17 generate examples,
three real-net cases and three case expressions. The next review
preserved all 1,573 passes, added the 66 formerly refused valid cases
and diagnosed 13 more invalid programs. No exclusion, deviation,
order-sensitive result or existing failure changed in the second review.

## Six deliberate differences

The oracle accepts each original program. Preserve each difference as
a failure in the comparison. The [paired controls](../../crates/rspice-veriloga/tests/digital_grammar.rs)
exercise a portable equivalent and pin the diagnostic. Section numbers
refer to [IEEE 1364-2005](https://ieeexplore.ieee.org/document/1620780).

| Row | Reason and portable form |
| --- | --- |
| `pr478` | Legacy protection markers are unsupported. Section 19.10 specifies a protect pragma. Supply plaintext. |
| `undef` | Section 19.3.2 removes the definition. RSpice diagnoses a direct use as undefined. Test existence with `ifndef` or supply a replacement. |
| `macro_str_esc` | Two backticks outside a macro body are not a macro use under §19.3.1, Syntax 19-3. Use a quoted string in the definition. |
| `param_test3` | The target has no parameters to override under §12.2. Declare the formal or remove the override. |
| `timing_check_syntax` | A.7.5.2 requires a variable notifier. Use a reg for the setup notifier. |
| `timing_check_delayed_signals` | The same rule applies to setuphold, even with delayed input signals. Use a reg for the notifier. |

## Formerly refused inputs

The 66 valid programs comprise 45 self-checking runs and 21 gold comparisons.
The [grammar](../../crates/rspice-veriloga/tests/digital_grammar.rs),
[process](../../crates/rspice-veriloga/tests/digital_process_execution.rs)
and [host](../../crates/rspice-core/src/xspice/verilog/tests.rs) tests
exercise the changes independently of the external fixtures.

| Area | Valid inputs | Examples and features |
| --- | ---: | --- |
| Process scheduler | 16 | `automatic_events`, `force_lval_part`, fork, named events and partial writes |
| Hierarchy and ports | 14 | `defparam4`, `inout`, indexed overrides and non-ANSI port mappings |
| Driver delays | 12 | `delay3`, `delayed_sfunc`, nonconstant and real net delays |
| Routine storage and binding | 9 | `task_mem`, `task_bypath`, local arrays and hierarchical enables |
| Packed and unpacked data | 5 | `array_packed_2d`, `pr3409749`, multiple packed dimensions and replication |
| Real data and ports | 4 | `real_logical`, `parameter_type`, nonfinite constants and realtime |
| Grammar and constants | 4 | `constfunc12`, `pr722`, four-state constant typing and reg forms |
| Keyword sets | 2 | `pr1752823b`, `pr3296466b`, plain Verilog permits `inf` and `connect` as identifiers |

Two new passes retain explicit harness caveats. RSpice does not define
`__ICARUS__`. As a result, `array_lval_select4a` and `constfunc15` execute
different branches from the oracle for selected out-of-range writes
and real arrays. In separate RSpice runs with that macro defined, both
programs also matched Icarus standard output after newline normalization.
These supplemental runs add no rows.

The 13 new negative matches have specific causes.

* `port-test4a` and `port-test4b` redeclare ports. `br_gh1173` uses a port
  as a scope. `function4` declares a parameter but no input port.
* `array_lval_select4b`, `undef_lval_select3b/3c` and `undef_lval_select4b/4c`
  attempt nonconstant selections in procedural overrides.
  `automatic_error3` defers an event control that uses automatic storage.
* `partsel_reversed_idx2/4/6` reverse the declared direction of a packed
  dimension. In the first case Icarus diagnoses a continuous drive on a
  variable first. A separate net target isolates the reversed direction.

The 67 residual refusals all target invalid programs. Stopping before the
intended language error earns no credit.

## Excluded configurations

Of 356 exclusions, 128 specify a SystemVerilog generation, 78 hit the
lexical SystemVerilog filter, 20 require SDF and 23 use extra system
tasks. Another 95 need different harness options, generation flags or
test kinds. The remaining 12 run separately with `--ams`. A supplementary
mode check matched expected outcomes on 19 of 128 explicit SystemVerilog
rows, 42 of 78 lexical hits in the default mode and 3 of 20 SDF rows.
These figures include expected compiler errors. They confer no base
credit. The RSpice SystemVerilog reader uses its 2017 keyword table,
so an older Icarus generation flag is not an exact mode match.

## Scheduling and trace differences

Keep the 19 existing language differences and their individual section
references in the manifest. For `br_gh156` the VCD has the same identifiers,
tick numbers and values. With no time directive the default unit is 1 ns
here and 1 s in Icarus. The real declarations report 64 bits here and 1 in
Icarus. Sections 18.2.3.5, 18.2.3.7 and 19.8 cover those fields.

Both active orders matter under §11.4.2. In separate source and reverse
runs, four of the original 15 order-sensitive rows had equivalent output
line multisets and 11 differed in values or line counts. Initialization,
coincident clock/reset changes and competing processes can race.
`pr1864115` is an additional runtime limitation. In reverse order
`$bitstoreal` sees a high-impedance input before its driver initializes.
The [deterministic control](../../tools/rspice-conformance/src/suites/verilog/ivtest/runner.rs)
arms the subscriber before the first edge, drives inputs away from that
edge, initializes data before conversion and waits for the delayed
nonblocking update. It must pass both schedules.
