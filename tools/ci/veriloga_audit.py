"""Check the named Verilog-AMS regressions, with optional replay and full SAR evidence."""

import argparse
import csv
from collections import Counter
import math
from pathlib import Path
import re
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]
# Frozen 15 December 2026 baseline. A change of outcome never renames a control.
BASELINE = {
    "PASS": """spline_1 second_ddt_gear nested_delay_via_real nested_slew_via_real
               nested_laplace_via_real hb_tahb hb_dc5 monitor_continuous expanded mixed_sample sar""",
    "FAIL": """spline_2 spline_3 second_ddt_default second_ddt_trap limexp nested_delay
               nested_slew nested_laplace hb_dc0 monitor_abstime monitor_realtime monitor_once
               usage_bus usage_case usage_include usage_include_I""",
    "GAP": """noise_file two_inputs transition_tol laplace_tol ranges instance
              function_array sdf wreal4state""",
}
NAMES = {case for group in BASELINE.values() for case in group.split()}
FRONT = "veriloga/tests/"
CORE = "core/tests/veriloga/"
TASKS = "core/tests/veriloga_system_tasks"
CLI = "cli/tests/compile_va"
SDF = "core/src/xspice/verilog/tests/sdf"
# One row per parameterized test. Multiple inputs of one test are distinct cases.
TESTS = (
    ("spline_1 spline_2 spline_3", FRONT + "table_higher_derivatives", "table_slope_ac_matches_the_analytic_curvature_and_centered_dc_difference"),
    ("second_ddt_default second_ddt_trap second_ddt_gear mixed_sample", CLI, "ramp_history_and_clocked_samples_match_physical_time"),
    ("limexp", CORE + "veriloga_dc_lifecycle", "limexp_dc_value_and_ac_gain_follow_the_deck_even_on_a_warm_cache"),
    ("nested_delay nested_delay_via_real nested_slew nested_slew_via_real nested_laplace nested_laplace_via_real",
     FRONT + "nested_state_sites", "direct_split_and_sibling_operators_match_their_complex_transfer"),
    ("hb_dc0", CORE + "veriloga_hb", "a_bias_dependent_idt_starts_the_orbit_from_its_initial_condition"),
    ("hb_tahb hb_dc5", CORE + "veriloga_hb", "two_root_idt_with_matched_or_implicit_bias_agrees_with_a_transient_start"),
    ("monitor_abstime monitor_realtime", TASKS, "analog_monitor_prints_bare_clocks_without_triggering_on_them"),
    ("monitor_once monitor_continuous", TASKS, "analog_monitor_follows_accepted_values_across_rejected_trials"),
    ("usage_bus expanded", CLI, "usage_drives_discrete_bus_bits_in_declared_order"),
    ("usage_case", CLI, "usage_keeps_case_distinct_pins_on_separate_spice_nodes"),
    ("usage_include usage_include_I", CLI, "usage_records_ordered_roots_and_run_accepts_the_same_flags"),
    ("noise_file", CORE + "veriloga_noise", "measured_spectra_match_inline_density_and_integrated_power"),
    ("two_inputs", CLI, "two_input_table_interpolates_both_independent_drive_voltages"),
    ("laplace_tol", CORE + "language_forms", "laplace_tolerance_controls_transient_accuracy_and_preserves_ac_gain"),
    ("transition_tol", CORE + "veriloga_mixed_signal_regressions", "transition_tolerance_resolves_delayed_corners_without_moving_hdl_ticks"),
    ("ranges", CORE + "veriloga_instance_parameters", "interval_sets_agree_on_model_instance_and_sweep_values"),
    ("instance", CORE + "veriloga_instance_parameters", "instance_query_binds_device_and_child_names_on_cache_reuse"),
    ("function_array", CORE + "language_forms", "function_array_identity_has_unity_dc_and_ac_gain"),
    ("sdf", SDF, "absolute_and_incremental_paths_retain_already_scheduled_edges_in_vcd"),
    ("wreal4state", "core/src/xspice/verilog/tests/wreal4state", "equal_and_conflicting_drivers_warn_and_only_state_changes_wake"),
)


# 16 December 2026 has a separate denominator. The CLI had 18 controls,
# ten mismatches, one compiler error and one refusal. Each backend had
# six controls and three mismatches. Require numerical evidence for all.
DEC16_CLI = {
    **{f"relay_{analysis}_{kind}": values
       for kind in ("implicit", "explicit")
       for analysis, values in (("dc", (5, 0)), ("ac", (1, 1)),
                                ("tran", (5, 0, 5)), ("ams", (5, 0, 5)))},
    **{f"{case}_{kind}": values
       for kind in ("plain", "literal", "parameter")
       for case, values in (("parallel_dc", (1.2, 2.4)), ("parallel_ac", (1.2, 1.2)),
                            ("same_branch", (5, 10)), ("probe", (1, 1)))},
    "zero_trip_literal": (1, 1), "zero_trip_parameter": (1, 1),
    "asinh_10": (1 / math.sqrt(1.25**2 + .01),) * 2,
    "acosh_10": (1 / math.sqrt(1.25**2 - .01),) * 2,
    "asinh_1e+200": (.8, .8), "acosh_1e+200": (.8, .8),
    "stim_table_inline": (2, 2), "stim_table_temp": (2, 2),
    "clock_bit": (0, 1, 1, 2, 2, 3), "clock_alias": (0, 1, 1, 2, 2, 3),
}
DEC16_MATRIX = {
    **{f"{case}/gate={gate}": (5 * (1 - gate),)
       for case in ("relay", "explicit", "runtime") for gate in (0, 1)},
    **{f"{case}/gate=0": (1.2,) for case in ("direct", "one", "parameter")},
}
DEC16_TESTS = (
    ("""relay_dc_implicit relay_ac_implicit relay_tran_implicit relay_ams_implicit
        relay_dc_explicit relay_ac_explicit relay_tran_explicit relay_ams_explicit""",
     CORE + "branch_sources", "relay_implicit_off_matches_explicit_off"),
    ("""parallel_dc_plain parallel_ac_plain same_branch_plain probe_plain
        parallel_dc_literal parallel_ac_literal same_branch_literal probe_literal
        parallel_dc_parameter parallel_ac_parameter same_branch_parameter probe_parameter""",
     CORE + "branch_sources", "loop_preserves_branch_identity_and_currents"),
    ("zero_trip_literal zero_trip_parameter", CORE + "branch_sources", "empty_loop_keeps_branch_open"),
    ("asinh_10 acosh_10 asinh_1e+200 acosh_1e+200", CORE + "language_forms",
     "inverse_hyperbolic_gain_matches_dc_slope"),
    ("stim_table_inline stim_table_temp", CORE + "language_forms", "inline_ac_table_matches_temporary"),
    ("clock_bit", CORE + "analog_event_subscriptions", "audit_clock_bit"),
    ("clock_alias", CORE + "analog_event_subscriptions", "audit_clock_alias"),
)
DEC16_MATRIX_TEST = (FRONT + "branch_matrix", "branch_matrix_matches_external_load")


# Keep each original case unique above. The same input family can also
# require a precise diagnostic, a numerical oracle or a second backend.
CONTROLS = (
    (FRONT + "table_multidimensional", "bilinear_value_partials_mixed_derivative_and_two_ac_excitations"),
    (FRONT + "table_multidimensional", "malformed_layouts_name_the_bad_dimension_or_row"),
    (FRONT + "transition_tolerance", "a_late_discrete_edge_refines_only_outside_the_authored_window"),
    ("veriloga/src/semantic/tests", "transition_time_tolerance_must_be_constant_nonnegative_and_finite"),
    (CLI, "laplace_accepts_the_fourth_operand_in_a_usage_deck"),
    ("veriloga/src/laplace", "invalid_laplace_tolerance_points_at_the_operand_even_for_static_gain"),
    (SDF, "missing_file_bad_binding_and_invalid_scale_are_distinct_failures"),
)

# Regressions from the six independent replays and the reviewer cross-checks.
# The external replay programs are local to the audit. Their full reports
# remain separate evidence from these tracked tests.
REVIEW = {
    "language": (
        ("veriloga/src/preprocessor", "arguments_are_substituted_simultaneously_even_across_nested_calls"),
        (FRONT + "expression_semantics", "analog_function_parameters_are_typed_local_constants"),
        (FRONT + "array_vars", "child_parameter_overrides_read_the_parents_array_in_its_own_scope"),
    ),
    "mixed": (
        (CORE + "authored_connect_modules", "real_outputs_convert_per_selected_segment_across_hierarchy"),
        (CORE + "mixed_live_supply", "supply_formals_follow_x_card_terminals_for_adc_and_dac"),
        (CORE + "mixed_live_supply", "merged_supply_ports_require_the_same_effective_rail"),
    ),
    "numerics": (
        (FRONT + "ddt_history", "charge_corner_settles_and_integrated_current_converges"),
        (CORE + "veriloga_noise", "noise_table_log_interpolates_in_log_coordinates"),
    ),
    "digital": (
        ("core/src/xspice/verilog/tests/hierarchical", "hierarchical_time_queries_use_the_declaring_module_across_calls_and_delays"),
        ("core/src/xspice/verilog/tests/files", "dumpvars_selects_memory_words_once_at_registration"),
        ("cli/tests/convert_roundtrip", "esave_all_exports_case_distinct_hdl_events_to_csv_and_vcd"),
    ),
    "workflow": (
        (CLI, "saved_project_profiles_survive_relocation_worker_compile_and_source_export"),
        (CLI, "usage_carries_macro_removals_and_quoted_definitions_into_a_fresh_run"),
    ),
    "backends": (
        (FRONT + "nested_state_sites", "nested_and_split_histories_agree_after_rejection_and_restore"),
        (CORE + "veriloga_instance_parameters", "ekv26_source_m_against_explicit_parallel_devices"),
    ),
    "crosscheck": (
        (FRONT + "expression_semantics", "analog_function_calls_resolve_actuals_in_caller_and_free_names_in_definition"),
        (FRONT + "expression_semantics", "analog_function_substitution_preserves_declared_real_types"),
        (FRONT + "expression_semantics", "integer_loop_counters_keep_assignment_rounding_and_division_when_unrolled"),
        (CORE + "measure_event_operands", "hdl_event_measurements_preserve_spelling_in_both_save_orders"),
        (CORE + "veriloga_instance_parameters", "instance_and_model_expressions_follow_the_device_temperature"),
    ),
}


def exact_cases(names, expected=NAMES):
    counts = Counter(names)
    duplicate = sorted(name for name, count in counts.items() if count > 1)
    if duplicate or set(counts) != expected:
        raise ValueError(f"duplicate {duplicate}, missing {sorted(expected - counts.keys())}, "
                         f"unexpected {sorted(counts.keys() - expected)}")


def check_test(source, name):
    attrs = re.findall(rf"^((?:[ \t]*#\[[^\n]+\]\s*\n)+)[ \t]*fn {name}\(\)", source, re.M)
    if len(attrs) != 1 or "#[test]" not in attrs[0] or re.search(r"\bignore\b", attrs[0]):
        raise ValueError(f"missing, duplicate or ignored test: {name}")


def check_inventory():
    if len(NAMES) != 36 or [len(group.split()) for group in BASELINE.values()] != [11, 16, 9]:
        raise ValueError("expected 11 controls, 16 original failures and 9 original gaps")
    exact_cases(["sar", *(case for group, _, _ in TESTS for case in group.split())])
    if (len(DEC16_CLI), len(DEC16_MATRIX)) != (30, 9):
        raise ValueError("expected 30 CLI cases and 9 matrix cases per backend")
    exact_cases((case for group, _, _ in DEC16_TESTS for case in group.split()), set(DEC16_CLI))
    checks = [(file, test) for _, file, test in TESTS]
    checks.extend((file, test) for _, file, test in DEC16_TESTS)
    checks.append(DEC16_MATRIX_TEST)
    checks.extend(CONTROLS)
    for group in REVIEW.values():
        checks.extend(group)
    if len(checks) != len(set(checks)):
        raise ValueError("duplicate Verilog-A regression test")
    for file, test in checks:
        check_test((ROOT / f"crates/rspice-{file}.rs").read_text(encoding="utf-8"), test)
    if not (SAR / "deck/full.tran.cir").is_file() or len(staircase()) != 32:
        raise ValueError("missing full SAR deck or 32-code stimulus")


def check_replay(rows):
    rows = list(rows)
    exact_cases(row["case"] for row in rows)
    for row in rows:
        observation = (row["observation"] or "").strip()
        if (row["status"] != "PASS" or not observation
                or re.search(r"\b(?:nan|inf(?:inity)?)j?\b", observation, re.I)):
            raise ValueError(f"{row['case']}: expected PASS with finite evidence, got {row}")


def check_dec16(cli, vm, native):
    """Check observed values against independent oracles, ignoring the input's expected column."""
    for suite, rows, targets in (("cli", cli, DEC16_CLI), ("matrix-VM", vm, DEC16_MATRIX),
                                 ("matrix-native", native, DEC16_MATRIX)):
        matrix = suite != "cli"
        cases = [(f"{row['case']}/gate={row['gate']}" if matrix else row["case"], row)
                 for row in rows]
        exact_cases((case for case, _ in cases), set(targets))
        for case, row in cases:
            evidence = row["measured_V" if matrix else "observed"] or ""
            actual = tuple(map(float, evidence.split(",")))
            expected = targets[case]
            if ((row["status"] or "").upper() != "PASS" or len(actual) != len(expected)
                    or not all(math.isclose(a, b, rel_tol=1e-7, abs_tol=1e-8)
                               for a, b in zip(actual, expected))):
                raise ValueError(f"{suite}/{case}: expected PASS at {expected}, got {row}")


SAR = ROOT / "tests/mixed-corpus/c04-sar8"


def staircase():
    text = (SAR / "net/vin_codes.cir").read_text(encoding="utf-8")
    # Read each mid-code level at its leading edge, before the hold.
    return [int(float(v) * 256) for v in re.findall(r"[\d.]+u\s+([\d.]+)", text)][::2]


def check_vcd(text):
    """Verify the actual 32 conversion ticks and eight wires, independent of $display."""
    scale = re.search(r"\$timescale\s+(\d+)\s+(fs|ps|ns|us)\s+\$end", text)
    if not scale or not int(scale[1]):
        raise ValueError("missing or invalid SAR timescale")
    tick_fs = int(scale[1]) * {"fs": 1, "ps": 1000, "ns": 10**6, "us": 10**9}[scale[2]]
    eoc, = re.findall(r"\$var wire 1 (\S+) eoc \$end", text, re.I)
    wires = {key: int(n) for key, n in re.findall(r"\$var wire 1 (\S+) b([0-7]) \$end", text, re.I)}
    if sorted(wires.values()) != list(range(8)) or eoc in wires:
        raise ValueError("expected distinct SAR wires b0..b7 and eoc")
    bits = ["x"] * 8
    edges, codes, tick = [], [], 0
    for line in text.splitlines():
        if line.startswith("#"):
            tick = int(line[1:]) * tick_fs
        elif line[1:] in wires:
            bits[wires[line[1:]]] = line[0]
        elif line == "1" + eoc:
            edges.append(tick)
            codes.append(int("".join(reversed(bits)), 2))
    expected = [(950 + k * 1000) * 10**6 for k in range(32)]
    if codes != staircase():
        raise ValueError(f"wrong SAR wire values: {codes}")
    if edges != expected or tick != expected[-1]:
        raise ValueError(f"wrong SAR EOC ticks or finish (fs): {edges}, {tick}")


def run_sar(executable):
    with tempfile.TemporaryDirectory() as directory:
        vcd = Path(directory) / "sar.vcd"
        result = subprocess.run(
            [executable.resolve(), "run", SAR / "deck/full.tran.cir", "-f", "vcd", "-o", vcd, "--no-store"],
            cwd=directory, capture_output=True, text=True, encoding="utf-8", timeout=1800,
        )
        if result.returncode:
            raise ValueError(result.stderr)
        codes = [(int(k), int(v)) for k, v in re.findall(r"^(\d+) (\d+)\s*$", result.stdout, re.M)]
        if codes != list(enumerate(staircase())):
            raise ValueError(f"wrong SAR conversion sequence: {codes}")
        check_vcd(vcd.read_text(encoding="utf-8"))
        print(f"sar: {len(codes)} ordered conversions, finish at 31.95 us")


def check_capability_versions(update=False):
    """Make the published compiler and worker contract follow their declarations."""
    crate = ROOT / "crates/rspice-veriloga"
    readme = crate / "README.md"
    text = readme.read_text(encoding="utf-8")
    expected = text
    for module, name, label in (
        ("canonical_ir/metadata.rs", "CANONICAL_IR_SCHEMA_VERSION", "canonical IR"),
        ("wasm_jit/mod.rs", "WASM_JIT_ABI_VERSION", "browser JIT ABI"),
        ("wasm_jit/mod.rs", "WASM_JIT_EMITTER_VERSION", "emitter"),
    ):
        source = (crate / "src" / module).read_text(encoding="utf-8")
        version, = re.findall(rf"^pub const {name}: u32 = ([0-9]+);", source, re.M)
        expected, count = re.subn(rf"{label} [0-9]+(?=[,\]])", f"{label} {version}", expected)
        if count != 1:
            raise ValueError(f"expected a single capability entry for {name}")
    if text != expected:
        if not update:
            raise ValueError("refresh the capability matrix with veriloga_audit.py --update-versions")
        readme.write_text(expected, encoding="utf-8")


if __name__ == "__main__":
    from veriloga_followup import runner

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--replay", type=Path, help="complete replay TSV, including SAR")
    parser.add_argument("--dec16", type=Path, nargs=3, metavar=("CLI", "VM", "NATIVE"),
                        help="December 16 CLI and branch-matrix replay TSVs")
    parser.add_argument("--sar", type=Path, help="run the full 32-code fixture with this rspice binary")
    parser.add_argument("--followup", choices=runner.MODES,
                        help="separate 1,241-observation follow-up and harness self-tests")
    parser.add_argument("--followup-out", type=Path, help="new directory for fresh JSON and prior replay TSVs")
    parser.add_argument("--followup-cli", type=Path, help="shipped binary for --followup principal or release")
    parser.add_argument("--update-versions", action="store_true",
                        help="refresh the compiler README's capability versions")
    args = parser.parse_args()
    check_capability_versions(args.update_versions)
    if args.followup_cli and args.followup not in ("principal", "release"):
        parser.error("--followup-cli is only for --followup principal or release")
    if args.followup_out and not args.followup:
        parser.error("--followup-out requires --followup")
    check_inventory()
    print("Inventoried 36 baseline cases, six independent review areas and reviewer cross-checks.")
    print("Inventoried December 16 separately: 30 CLI cases and 9 matrix cases per backend.")
    if args.replay:
        with args.replay.open(encoding="utf-8-sig") as source:
            check_replay(list(csv.DictReader(source, delimiter="\t")))
    if args.dec16:
        reports = []
        for path in args.dec16:
            with path.open(encoding="utf-8-sig") as source:
                reports.append(list(csv.DictReader(source, delimiter="\t")))
        check_dec16(*reports)
        print("December 16 replay passed: 30 CLI, 9 VM, 9 native.")
    if args.sar:
        run_sar(args.sar)
    if args.followup:
        runner.run(args.followup, args.followup_out, args.followup_cli, check_dec16)
