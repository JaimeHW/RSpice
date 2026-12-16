# Reviewing the Icarus selection

Use the [nightly job](../../.github/workflows/nightly.yml) with Icarus v13_0
and its matching `ivtest` tree. Set `RSPICE_IVTEST_DIR` to that tree. Run
`rspice-ivtest oracle` and `rspice-ivtest run`, then repeat both with
`--ams`. The latter selects the 12 `-gverilog-ams` rows. They are still
excluded from the [base manifest](ivtest-manifest.tsv). The
[separate manifest](ivtest-ams-manifest.tsv) has 11 executing examples
and one expected duplicate-declaration error. These exercise a digital
language mode and give no evidence about analog solver accuracy.

All 1,550 prior passes were preserved. Of the original 171 refusals,
17 generate examples, three real-net examples and three case expressions
now pass. Seven other refusals have more specific diagnoses. One VCD
differs in metadata and one startup race exposes a runtime limitation.
The base selection has 1,573 passes, six failures, 146 refusals, 356
exclusions, 20 deviations and 16 order-sensitive results.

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

## Remaining feature work

Of the remaining refusals, 80 target deliberately invalid programs.
Refusal before reaching their intended language error earns no credit.
The other 66 are tracked by implementation area for X6. Use these
representatives as acceptance tests alongside reduced positive and
negative controls before extending the supported subset.

| Owner | Valid inputs | Representative and gap |
| --- | ---: | --- |
| Process scheduler | 16 | `automatic_events`, `force_lval_part`, fork, named events and partial writes |
| Hierarchy and ports | 14 | `defparam4`, `inout`, indexed overrides and non-ANSI port mappings |
| Driver delays | 12 | `delay3`, `delayed_sfunc`, nonconstant and real net delays |
| Routine storage and binding | 9 | `task_mem`, `task_bypath`, local arrays and hierarchical enables |
| Packed and unpacked data | 5 | `array_packed_2d`, `pr3409749`, multiple packed dimensions and replication |
| Real data and ports | 4 | `real_logical`, `parameter_type`, nonfinite constants and realtime |
| Grammar and constants | 4 | `constfunc12`, `pr722`, four-state constant typing and reg forms |
| Keyword sets | 2 | `pr1752823b`, `pr3296466b`, the default Verilog-AMS table reserves `inf` and `connect` |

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
