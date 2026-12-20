"""Black-box acceptance checks for an explicit RSpice executable."""

# Frozen independently of the source suite. Every packaged target executes
# this exact set, including the negative controls and their positive pairs.
ARCHIVE_IDS = tuple("CLI" + number for number in """
001 002 003 004 005 006 007 008 009 010 011 012 013 014 015
017 020 021 022 023 024 025 026 027 028 029 030 031 032 033
034 035 036 038 039 040 041 042 043 044 047 048 049 050 051
052 053 054 055 056 057 058 059 060 061 062 065 066 067 068
069 074 075 078 079 080 081 082 083 084 085 086 087 088 089
090 091 092 121 123 124 125 126 127 128
""".split())

# Independent of the drivers. Removing a check or accidentally reusing a name
# must fail qualification, even if all remaining commands report success.
NAMES = """
version health capabilities run_help stdin output_dash quickstart quick_convert
quick_compare timeout check_timings_alias run_timings_alias timings_result_alias
normal_result_alias missing_timings_directory delay_min delay_typ delay_max
paths_default paths_override transcript_alias rail step_implicit step_explicit
unsupported_only unsupported_beside_op unsupported_step meas_fail meas_pass
hdl_error rail_tap hdl_error_tap meas_fail_tap corners_1 corners_2 duplicate_cases
strict reuse_good reuse_bad vcd_xx vcd_01 vcd_xz vcd_names catalog models
meas_flag study_v1 study_v2 study_assert temp_flag temp_deck temp_env define_override
define_literal dc_ascending dc_descending dc_derived check_control.cir
run_control.cir check_tb.v run_tb.v wrapped_hdl converter_warnings timing_default
timing_override fatal_plain fatal_file parallel_0 parallel_1 parallel_2 parallel_3
parallel_4 parallel_5 axis_bless axis_compare select_convert select_compare noise
noise_auto noise_totals event_run event_bless event_recheck chunk_run cap_csv
cap_store cap_compare partial_bless step_convert extract_rc_step extract_steps
step_compare sweep_perf
""".split()
IDS = {name: f"CLI{i:03}" for i, name in enumerate(NAMES, 1)}

# Explicit additions keep every historical ID stable.
IDS["waivers"] = "CLI106"
IDS["implicit_meas"] = "CLI107"
IDS["study_dependencies"] = "CLI108"
IDS["efficiency"] = "CLI111"
IDS["schema"] = "CLI112"
IDS["cancel_publish"] = "CLI113"
IDS["io_reuse"] = "CLI114"
IDS["selector_conflicts"] = "CLI115"
IDS["vcd_semantics"] = "CLI116"
IDS["lossy"] = "CLI117"
IDS["promotion_roundtrip"] = "CLI118"
IDS["limit_boundary"] = "CLI119"
IDS["docs"] = "CLI120"
IDS["streams"] = "CLI121"
IDS["storage"] = "CLI122"
IDS["isolation"] = "CLI123"
IDS["dry_run"] = "CLI124"
IDS["reproducible"] = "CLI125"
IDS["digital_cli"] = "CLI126"
IDS["compare_policy"] = "CLI127"
IDS["compare_junit"] = "CLI128"
IDS["native_netlist"] = "CLI137"
IDS["remeasure"] = "CLI138"
IDS["campaign"] = "CLI139"
IDS["mc_continue"] = "CLI140"
IDS["spectrum_subset"] = "CLI141"
IDS["study_scope"] = "CLI142"
