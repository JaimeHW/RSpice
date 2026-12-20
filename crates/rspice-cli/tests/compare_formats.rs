//! Integration tests for `rspice compare`: cross-format golden comparison
//! and tolerance behavior.

mod common;

use common::{quiet_ok as rspice_ok, test_dir};

use std::path::{Path, PathBuf};
use std::process::Command;

const TRAN_DECK: &str = "* transient compare test
v1 in 0 sin(0 1 1k)
r1 in out 1k
c1 out 0 1u
.tran 10u 100u
.end
";

fn simulate(dir: &Path, format: &str, out_name: &str) -> PathBuf {
    let deck_path = dir.join("deck.sp");
    std::fs::write(&deck_path, TRAN_DECK).expect("write deck");
    let out = dir.join(out_name);
    rspice_ok(&[
        "run",
        deck_path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        format,
    ]);
    out
}

#[test]
fn raw_result_compares_against_csv_golden() {
    let dir = test_dir("raw_vs_csv");
    let raw = simulate(&dir, "raw", "result.raw");
    let csv = simulate(&dir, "csv", "golden.csv");

    rspice_ok(&[
        "compare",
        raw.to_str().unwrap(),
        csv.to_str().unwrap(),
        "--abstol",
        "1e-9",
    ]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hdf5_result_compares_against_raw_golden() {
    let dir = test_dir("h5_vs_raw");
    let h5 = simulate(&dir, "hdf5", "result.h5");
    let raw = simulate(&dir, "raw", "golden.raw");

    rspice_ok(&[
        "compare",
        h5.to_str().unwrap(),
        raw.to_str().unwrap(),
        "--abstol",
        "1e-9",
    ]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn differences_fail_with_verification_exit_code() {
    let dir = test_dir("diff");
    std::fs::write(dir.join("a.csv"), "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();
    std::fs::write(dir.join("b.csv"), "time,V(OUT)\n0,1.0\n1e-6,2.5\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("a.csv").to_str().unwrap(),
            dir.join("b.csv").to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success());
    assert_eq!(
        output.status.code(),
        Some(3),
        "comparison mismatches exit with the verification-failure code"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// JSON has no infinity, so an infinite error is reported as `null`. The
/// verdict never rests on that field: the comparison exits 3, the text report
/// says it failed, and every JSON verdict is false.
#[test]
fn infinite_errors_still_fail_in_text_and_json() {
    let dir = test_dir("infinite_error");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    let compare = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "compare"])
            .arg(&result)
            .arg(&golden)
            .args(flags)
            .output()
            .expect("run rspice")
    };
    for (result_value, golden_value, infinite) in [
        // Any difference from a golden zero is infinitely large relative to it.
        ("1", "0", "rel_diff"),
        // Finite values of opposite sign overflow their difference.
        ("1.5e308", "-1.5e308", "abs_diff"),
    ] {
        std::fs::write(&result, format!("time,V(x)\n0,{result_value}\n")).unwrap();
        std::fs::write(&golden, format!("time,V(x)\n0,{golden_value}\n")).unwrap();

        let text = compare(&[]);
        assert_eq!(text.status.code(), Some(3), "{text:?}");
        let stdout = String::from_utf8_lossy(&text.stdout);
        assert!(
            stdout.contains("Comparison FAILED")
                && stdout.contains("1 differences found")
                && stdout.contains("[1] V(x) @ 0:"),
            "{stdout}"
        );
        assert!(
            String::from_utf8_lossy(&text.stderr).contains("1 value difference(s)"),
            "{text:?}"
        );

        let json = compare(&["--json"]);
        assert_eq!(json.status.code(), Some(3), "{json:?}");
        let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
        for verdict in ["passed", "comparison_passed", "accepted"] {
            assert_eq!(report[verdict], false, "{report}");
        }
        assert_eq!(report["num_differences"], 1, "{report}");
        assert_eq!(report["differences"][0]["variable"], "V(x)", "{report}");
        assert!(report["differences"][0][infinite].is_null(), "{report}");
        assert!(report[format!("max_{infinite}")].is_null(), "{report}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A result file missing trailing points must FAIL against a longer golden
/// file — a simulation that died mid-run cannot pass regression by matching
/// on the overlap it did write.
#[test]
fn truncated_result_fails_against_longer_golden() {
    let dir = test_dir("trunc");
    std::fs::write(
        dir.join("golden.csv"),
        "time,V(OUT)\n0,1.0\n1e-6,2.0\n2e-6,3.0\n3e-6,4.0\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("result.csv"),
        "time,V(OUT)\n0,1.0\n1e-6,2.0\n2e-6,3.0\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert_eq!(
        output.status.code(),
        Some(3),
        "truncated result must fail; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("points"),
        "output should explain the point-count mismatch: {stdout}"
    );

    // Explicit opt-out compares the overlap only.
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
            "--allow-truncated",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(0));

    let _ = std::fs::remove_dir_all(&dir);
}

/// Golden variables absent from the result are missing coverage, not a
/// silent skip.
#[test]
fn missing_golden_variable_fails() {
    let dir = test_dir("missing_var");
    std::fs::write(
        dir.join("golden.csv"),
        "time,V(OUT),V(MID)\n0,1.0,0.5\n1e-6,2.0,1.0\n",
    )
    .unwrap();
    std::fs::write(dir.join("result.csv"), "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("V(MID)"),
        "output should name the missing variable: {stdout}"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
            "--ignore-missing",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(0));

    let _ = std::fs::remove_dir_all(&dir);
}

/// SPICE signal names are case-insensitive. `--ignore-missing` must not
/// turn a case-only spelling mismatch into a pass that compares only time.
#[test]
fn compare_matches_variables_case_insensitively_before_ignoring_missing() {
    let dir = test_dir("case_var");
    std::fs::write(dir.join("golden.csv"), "time,v(out)\n0,1.0\n1e-6,2.0\n").unwrap();
    std::fs::write(dir.join("result.csv"), "time,V(OUT)\n0,1.0\n1e-6,9.0\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
            "--ignore-missing",
        ])
        .output()
        .expect("run rspice");

    assert_eq!(
        output.status.code(),
        Some(3),
        "case-only variable differences must still compare the signal; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("V(OUT)") || stdout.contains("v(out)"),
        "output should identify the compared signal: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compare_variable_filter_accepts_bare_voltage_node_name() {
    let dir = test_dir("bare_var");
    std::fs::write(
        dir.join("golden.csv"),
        "time,V(OUT),V(IN)\n0,1.0,5.0\n1e-6,2.0,5.0\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("result.csv"),
        "time,V(OUT),V(IN)\n0,1.0,5.0\n1e-6,9.0,5.0\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
            "--variables",
            "out",
        ])
        .output()
        .expect("run rspice");

    assert_eq!(
        output.status.code(),
        Some(3),
        "bare node filter should select V(OUT) and catch the drift; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("V(OUT)"),
        "output should name the selected voltage signal: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// --bless bootstraps a missing golden and accepts drift on demand.
#[test]
fn bless_updates_the_golden_file() {
    let dir = test_dir("bless");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(&result, "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();

    // Bootstrap: golden does not exist yet.
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            result.to_str().unwrap(),
            golden.to_str().unwrap(),
            "--bless",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(0));
    assert!(golden.exists(), "--bless must create the golden file");

    // Drift: result changes, bless accepts it, plain compare then passes.
    std::fs::write(&result, "time,V(OUT)\n0,1.0\n1e-6,2.5\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            result.to_str().unwrap(),
            golden.to_str().unwrap(),
            "--bless",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(0));

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            result.to_str().unwrap(),
            golden.to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert_eq!(
        output.status.code(),
        Some(0),
        "blessed golden must now match"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// --interpolate resamples the result onto the golden grid, so a finer
/// (or shifted) time base compares point-for-point instead of failing on
/// the point count.
#[test]
fn interpolate_compares_across_different_grids() {
    let dir = test_dir("interp");
    // Result: ramp sampled at 0.5us; golden: the same ramp at 1us.
    std::fs::write(
        dir.join("result.csv"),
        "time,V(OUT)\n0,1.0\n5e-7,1.5\n1e-6,2.0\n1.5e-6,2.5\n2e-6,3.0\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("golden.csv"),
        "time,V(OUT)\n0,1.0\n1e-6,2.0\n2e-6,3.0\n",
    )
    .unwrap();

    // Without interpolation the differing grids are a structural failure.
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(3));

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
            "--interpolate",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    // A golden grid extending beyond the result must refuse to extrapolate.
    std::fs::write(
        dir.join("long_golden.csv"),
        "time,V(OUT)\n0,1.0\n1e-6,2.0\n5e-6,6.0\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("long_golden.csv").to_str().unwrap(),
            "--interpolate",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("extrapolate"),
        "refusal should explain why: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compare_variable_filter_matches_complex_signal_aliases() {
    let dir = test_dir("complex_filter_aliases");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    let csv = "frequency,Re(V(out)),Im(V(out)),Re(I(V1)),Im(I(V1))\n\
               1.0e3,1.0,0.25,-0.01,0.02\n\
               1.0e4,0.5,-0.75,-0.02,0.03\n";
    std::fs::write(&result, csv).unwrap();
    std::fs::write(&golden, csv).unwrap();

    for requested in ["V(out)", "v(OUT)", "out", "Re(V(out))"] {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args([
                "compare",
                result.to_str().unwrap(),
                golden.to_str().unwrap(),
                "--variables",
                requested,
            ])
            .output()
            .expect("run rspice");
        assert_eq!(
            output.status.code(),
            Some(0),
            "{requested} should select V(out) real/imag parts; stdout: {}; stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ignoring_missing_variables_still_requires_signal_coverage() {
    let dir = test_dir("explicit_ignore_missing");
    std::fs::write(dir.join("result.csv"), "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();
    std::fs::write(dir.join("golden.csv"), "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
            "--variables",
            "V(MISSING)",
            "--ignore-missing",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("no dependent signals"));
    let output = common::compare(
        &dir.join("result.csv"),
        &dir.join("golden.csv"),
        &[
            "--variables",
            "V(MISSING)",
            "--variables",
            "V(OUT)",
            "--ignore-missing",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["num_signals"], 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_axis_alone_cannot_pass_or_become_a_golden() {
    let dir = test_dir("axis_only");
    let axis = dir.join("axis.csv");
    let actual = dir.join("actual.csv");
    let missing = dir.join("new.csv");
    let original = "time,V(out)\n0,17\n1,-200\n";
    std::fs::write(&axis, "time\n0\n1\n").unwrap();
    std::fs::write(&actual, original).unwrap();
    for flags in [&[][..], &["--ignore-missing", "--allow-truncated"][..]] {
        let result = common::compare(&actual, &axis, flags);
        assert_eq!(result.status.code(), Some(3), "{result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["num_signals"], 0);
        assert_eq!(report["passed"], false);
        for golden in [&missing, &actual] {
            let mut approve = vec!["--bless"];
            approve.extend_from_slice(flags);
            let result = common::compare(&axis, golden, &approve);
            assert_eq!(result.status.code(), Some(3), "{result:?}");
            assert!(String::from_utf8_lossy(&result.stderr).contains("no dependent signals"));
            assert!(!missing.exists());
            assert_eq!(std::fs::read_to_string(&actual).unwrap(), original);
        }
    }
    let alias = common::compare(&actual, &dir.join("./actual.csv"), &["--bless"]);
    assert_eq!(alias.status.code(), Some(2), "{alias:?}");
    let prefix = dir.join("prefix.csv");
    for rows in ["0,99\n", "0,99\n0.5,42\n", "0,99\n0.1,10\n0.9,42\n"] {
        std::fs::write(&prefix, format!("time,V(out)\n{rows}")).unwrap();
        let truncated = common::compare(&prefix, &actual, &["--bless", "--allow-truncated"]);
        assert_eq!(truncated.status.code(), Some(3), "{truncated:?}");
        assert_eq!(std::fs::read_to_string(&actual).unwrap(), original);
    }
    std::fs::write(&prefix, "time,V(out)\n0,99\n0.5,42\n1,-200\n").unwrap();
    let full_range = common::compare(&prefix, &actual, &["--bless", "--interpolate"]);
    assert!(full_range.status.success(), "{full_range:?}");
}

#[test]
fn approval_cannot_discard_a_reference_probe_even_when_unselected() {
    let dir = test_dir("preserve_reference_probes");
    let golden = dir.join("reference.csv");
    let result = dir.join("result.csv");
    let original = "time,V(a),V(b)\n0,0,1\n1,0,1\n";
    std::fs::write(&golden, original).unwrap();
    for probe in ["V(a)", "V(c)"] {
        std::fs::write(&result, format!("time,{probe}\n0,1\n1,2\n")).unwrap();
        for flags in [
            &["--bless"][..],
            &["--bless", "--ignore-missing", "--variables", probe][..],
        ] {
            let refusal = common::compare(&result, &golden, flags);
            assert_eq!(refusal.status.code(), Some(3), "{refusal:?}");
            assert!(String::from_utf8_lossy(&refusal.stderr).contains("missing reference signal"));
            assert_eq!(std::fs::read_to_string(&golden).unwrap(), original);
        }
    }
}

/// NaN is malformed waveform input, not a value that can compare equal.
#[test]
fn nonfinite_values_are_rejected_before_comparison() {
    let dir = test_dir("nan");
    std::fs::write(dir.join("golden.csv"), "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();
    std::fs::write(dir.join("result.csv"), "time,V(OUT)\n0,1.0\n1e-6,NaN\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert!(
        !output.status.success(),
        "NaN in the result must fail comparison"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("non-finite value"),
        "stderr should explain the malformed value: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_compare_tolerances_are_usage_errors() {
    let dir = test_dir("negative_tolerances");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    let csv = "time,V(OUT)\n0,1.0\n1e-6,2.0\n";
    std::fs::write(&result, csv).unwrap();
    std::fs::write(&golden, csv).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            result.to_str().unwrap(),
            golden.to_str().unwrap(),
            "--abstol=-1",
            "--reltol=-1",
        ])
        .output()
        .expect("run rspice");
    assert_eq!(
        output.status.code(),
        Some(2),
        "invalid compare tolerances are usage errors"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--abstol") || stderr.contains("--reltol"),
        "stderr should identify the invalid tolerance: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ragged_delimited_rows_are_rejected_before_comparison() {
    let dir = test_dir("ragged_csv");
    std::fs::write(dir.join("golden.csv"), "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();
    std::fs::write(
        dir.join("result.csv"),
        "time,V(OUT)\n0,1.0\n1e-6\n2e-6,3.0,extra\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.csv").to_str().unwrap(),
            dir.join("golden.csv").to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert!(
        !output.status.success(),
        "ragged delimited input must not silently compare"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("row 3") && stderr.contains("expected 2 columns"),
        "stderr should name the ragged row and expected width: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bless_missing_golden_validates_result_before_copying() {
    let dir = test_dir("bless_missing_ragged_csv");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(&result, "time,V(OUT)\n0,1.0\n1e-6\n2e-6,3.0,extra\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            result.to_str().unwrap(),
            golden.to_str().unwrap(),
            "--bless",
        ])
        .output()
        .expect("run rspice");
    assert!(
        !output.status.success(),
        "malformed result must not be blessed into a missing golden"
    );
    assert!(
        !golden.exists(),
        "missing golden must not be created from malformed result"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("row 3") && stderr.contains("expected 2 columns"),
        "stderr should name the malformed result: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A digital bridge and a real event node, so a run has a dump to compare.
const XSPICE_EVENT_DECK: &str = "* xspice event compare test
v1 in 0 pulse(0 5 0 1n 1n 5n 10n)
abridge1 [in] [d] adc
adac [d] [out] dac
aobs out rnode obs
rout out 0 1k
.model adc adc_bridge(in_low=1 in_high=4)
.model dac dac_bridge(out_low=0 out_high=5 out_undef=2.5)
.model obs v_to_real(gain=2)
.tran 1n 20n
.end
";

fn simulate_deck(dir: &Path, deck: &str, format: &str, out_name: &str) -> PathBuf {
    let deck_path = dir.join("event_deck.sp");
    std::fs::write(&deck_path, deck).expect("write deck");
    let out = dir.join(out_name);
    rspice_ok(&[
        "run",
        deck_path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "-f",
        format,
    ]);
    out
}

/// A dump compares like any other result: against another dump, and against
/// the same dump written as a table.
///
/// Native comparison checks event ticks. Only explicit projection may
/// compare the sampled table exported from that dump.
#[test]
fn a_dump_compares_against_another_dump_and_against_its_own_table() {
    let dir = test_dir("vcd_vs_vcd");
    let published = simulate_deck(&dir, XSPICE_EVENT_DECK, "vcd", "result.vcd");
    let golden = simulate_deck(&dir, XSPICE_EVENT_DECK, "vcd", "golden.vcd");

    rspice_ok(&[
        "compare",
        published.to_str().unwrap(),
        golden.to_str().unwrap(),
        "--abstol",
        "0",
        "--reltol",
        "0",
    ]);

    let table = dir.join("golden.csv");
    rspice_ok(&[
        "convert",
        golden.to_str().unwrap(),
        table.to_str().unwrap(),
        "--to",
        "csv",
    ]);
    rspice_ok(&[
        "compare",
        published.to_str().unwrap(),
        table.to_str().unwrap(),
        "--lossy-table",
        "--abstol",
        "0",
        "--reltol",
        "0",
    ]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn store_vcd_approval_and_immediate_recheck_use_the_same_native_projection() {
    let dir = test_dir("store_vcd");
    let original = simulate_deck(&dir, XSPICE_EVENT_DECK, "vcd", "events.vcd");
    let store = dir.join("events.rsr");
    let approved = dir.join("approved.vcd");
    for (left, right, flags) in [
        (&store, &original, &[][..]),
        (&store, &approved, &["--bless"][..]),
        (&store, &approved, &["--abstol", "0", "--reltol", "0"][..]),
        (&approved, &store, &[][..]),
    ] {
        let result = common::compare(left, right, flags);
        assert!(result.status.success(), "{result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["projection"], "native_events");
        assert!(report["num_signals"].as_u64().unwrap() > 0);
        assert!(report["num_points"].as_u64().unwrap() > 0);
    }
    assert_eq!(
        std::fs::read(approved).unwrap(),
        std::fs::read(original).unwrap()
    );
}

/// One changed level fails the comparison, at the existing tolerances.
#[test]
fn a_dump_that_holds_a_different_level_fails_the_comparison() {
    let dir = test_dir("vcd_diff");
    let header = "$timescale\n\t1 ns\n$end\n\
                  $scope module events $end\n\
                  $var wire 1 ! clk $end\n\
                  $upscope $end\n\
                  $enddefinitions $end\n";
    std::fs::write(
        dir.join("result.vcd"),
        format!("{header}#0\n0!\n#1\n1!\n#2\n0!\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("golden.vcd"),
        format!("{header}#0\n0!\n#1\nx!\n#2\n0!\n"),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            dir.join("result.vcd").to_str().unwrap(),
            dir.join("golden.vcd").to_str().unwrap(),
        ])
        .output()
        .expect("run rspice");
    assert!(!output.status.success());
    assert_eq!(
        output.status.code(),
        Some(3),
        "a dump mismatch exits with the verification-failure code"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("D(clk)"),
        "the difference should name the dumped signal: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `TRAN_DECK` at a different amplitude, so its result differs from the golden.
const DRIFTED_TRAN_DECK: &str = "* transient compare test
v1 in 0 sin(0 1.5 1k)
r1 in out 1k
c1 out 0 1u
.tran 10u 100u
.end
";

fn compare_status(args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("compare")
        .args(args)
        .output()
        .expect("run rspice");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The results store a run leaves beside its output compares as that output does.
#[test]
fn a_results_store_compares_against_the_table_its_run_wrote() {
    let dir = test_dir("rsr_vs_csv");
    let csv = simulate(&dir, "csv", "result.csv");
    let store = dir.join("result.rsr");
    assert!(store.is_dir(), "the run leaves its store beside its output");
    rspice_ok(&[
        "compare",
        store.to_str().unwrap(),
        csv.to_str().unwrap(),
        "--abstol",
        "0",
        "--reltol",
        "0",
    ]);
}

/// A store blessed into a missing golden is written in the format the golden's extension names,
/// as the bytes the run's own output of that format holds.
#[test]
fn a_results_store_blesses_a_missing_golden_in_the_format_its_name_names() {
    let dir = test_dir("rsr_bless_missing");
    let csv = simulate(&dir, "csv", "result.csv");
    let store = dir.join("result.rsr");
    let golden = dir.join("golden.csv");
    let (code, stderr) =
        compare_status(&[store.to_str().unwrap(), golden.to_str().unwrap(), "--bless"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        std::fs::read(&golden).unwrap(),
        std::fs::read(&csv).unwrap(),
        "the blessed golden is the store as the run's own CSV"
    );

    let golden = dir.join("golden.h5");
    let (code, stderr) =
        compare_status(&[store.to_str().unwrap(), golden.to_str().unwrap(), "--bless"]);
    assert_eq!(code, Some(0), "{stderr}");
    let (code, stderr) = compare_status(&[
        csv.to_str().unwrap(),
        golden.to_str().unwrap(),
        "--abstol",
        "0",
        "--reltol",
        "0",
    ]);
    assert_eq!(code, Some(0), "the HDF5 golden holds the run: {stderr}");
}

/// A store blessed over a drifted golden keeps the golden's own format: a text rawfile stays a
/// text rawfile.
#[test]
fn a_results_store_blesses_an_existing_golden_in_the_golden_s_own_format() {
    let dir = test_dir("rsr_bless_ascii");
    let golden = simulate_deck(&dir, DRIFTED_TRAN_DECK, "ascii", "golden.raw");
    let raw = simulate(&dir, "raw", "result.raw");
    let store = dir.join("result.rsr");
    let (code, _) = compare_status(&[store.to_str().unwrap(), golden.to_str().unwrap()]);
    assert_eq!(code, Some(3), "the drifted golden differs from the run");

    let (code, stderr) =
        compare_status(&[store.to_str().unwrap(), golden.to_str().unwrap(), "--bless"]);
    assert_eq!(code, Some(0), "{stderr}");
    let blessed = String::from_utf8_lossy(&std::fs::read(&golden).unwrap()).into_owned();
    assert!(
        blessed.lines().any(|line| line.trim_end() == "Values:"),
        "the golden stays a text rawfile:\n{blessed}"
    );
    let (code, stderr) = compare_status(&[
        raw.to_str().unwrap(),
        golden.to_str().unwrap(),
        "--abstol",
        "0",
        "--reltol",
        "0",
    ]);
    assert_eq!(code, Some(0), "the golden now holds the run: {stderr}");
}

#[test]
fn a_recovered_store_can_be_inspected_but_cannot_validate_or_replace_a_golden() {
    use rspice_results_store::StoreDir;
    let dir = test_dir("recovered_store");
    let deck = TRAN_DECK.replace(".tran 10u 100u", ".tran 10u 100u 0 10n");
    let golden = simulate_deck(&dir, &deck, "csv", "full.csv");
    let full = dir.join("full.rsr");
    let original = std::fs::read(&golden).unwrap();
    assert_eq!(common::read_numeric_csv(&golden).1.len(), 10_002);
    let control = common::compare(&full, &golden, &[]);
    assert!(control.status.success(), "{control:?}");

    let partial = dir.join("partial.rsr");
    std::fs::create_dir_all(partial.join("runs")).unwrap();
    let segment = StoreDir::segment_name(0);
    let bytes = std::fs::read(full.join(&segment)).unwrap();
    std::fs::write(partial.join(&segment), &bytes[..bytes.len() * 3 / 4]).unwrap();
    std::fs::copy(
        full.join(StoreDir::MANIFEST),
        partial.join(StoreDir::MANIFEST),
    )
    .unwrap();
    let prefix = dir.join("prefix.csv");
    let conversion = common::convert_with_flags(&partial, &prefix, "csv", &[]);
    assert!(conversion.status.success(), "{conversion:?}");
    assert!(String::from_utf8_lossy(&conversion.stderr).contains("no sound END"));
    assert_eq!(common::read_numeric_csv(&prefix).1.len(), 4096);
    for flags in [
        &[][..],
        &["--bless"][..],
        &["--bless", "--allow-truncated", "--ignore-missing"][..],
    ] {
        let refused = common::compare(&partial, &golden, flags);
        assert_eq!(refused.status.code(), Some(3), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("no sound END"));
        assert!(refused.stdout.is_empty());
        assert_eq!(std::fs::read(&golden).unwrap(), original);
    }
    let manifest = full.join(StoreDir::MANIFEST);
    let before = std::fs::read(&manifest).unwrap();
    let alias = common::compare(&full, &manifest, &["--bless"]);
    assert_eq!(alias.status.code(), Some(2), "{alias:?}");
    assert_eq!(std::fs::read(&manifest).unwrap(), before);
}

#[test]
fn full_input_budget_applies_to_stores_before_projection_or_promotion() {
    let dir = test_dir("store_input_limits");
    let deck = TRAN_DECK.replace(".tran 10u 100u", ".tran 10u 100u 0 10n");
    let csv = simulate_deck(&dir, &deck, "csv", "full.csv");
    let store = dir.join("full.rsr");
    let (header, rows) = common::read_numeric_csv(&csv);
    let count = header.len() * rows.len();
    assert_eq!(count, 60_012);
    let reference = dir.join("golden.csv");
    let config = dir.join("budget.toml");
    for limit in [10, count - 1, count] {
        std::fs::write(
            &config,
            format!("[resources]\nmax_external_data_values={limit}\n"),
        )
        .unwrap();
        for source in [&store, &csv] {
            for operation in ["convert", "select", "compare", "bless"] {
                let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
                command
                    .args(["-q", "--error-format", "json", "--config"])
                    .arg(&config);
                let prior = "time,V(OUT)\n0,17\n";
                std::fs::write(&reference, prior).unwrap();
                match operation {
                    "compare" => {
                        command.arg("compare").arg(source).arg(&csv).arg("--json");
                    }
                    "bless" => {
                        command
                            .arg("compare")
                            .arg(source)
                            .arg(&reference)
                            .args(["--json", "--bless"]);
                    }
                    _ => {
                        command
                            .arg("convert")
                            .arg(source)
                            .arg(&reference)
                            .args(["--to", "csv"]);
                        if operation == "select" {
                            command.args(["--variables", "out", "--stop", "1n"]);
                        }
                    }
                }
                let output = command.output().unwrap();
                if limit == count {
                    assert!(output.status.success(), "{command:?}: {output:?}");
                } else {
                    assert_eq!(output.status.code(), Some(75), "{command:?}: {output:?}");
                    assert!(output.stdout.is_empty());
                    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
                    assert_eq!(error["error"]["resource"], "external_data_values");
                    assert_eq!(error["error"]["limit"], limit);
                    if source == &store {
                        assert_eq!(error["error"]["requested"], count);
                    }
                    assert_eq!(std::fs::read_to_string(&reference).unwrap(), prior);
                }
            }
        }
    }
}

#[test]
fn a_stopped_or_unverified_store_cannot_bootstrap_a_golden() {
    use rspice_results_store::{
        Axis, FileIo, Manifest, Member, RunMeta, RunStatus, Schema, SegmentWriter, Signal,
        SignalKind, StopReason, StoreDir,
    };
    let dir = test_dir("stopped_store");
    let store = dir.join("result.rsr");
    std::fs::create_dir_all(store.join("runs")).unwrap();
    let golden = dir.join("new.csv");
    let schema = Schema {
        x: Axis {
            name: "time".into(),
            unit: "s".into(),
        },
        signals: vec![Signal::new("v(in)", "V", SignalKind::Real)],
    };
    let segment = StoreDir::segment_name(0);
    let mut writer = SegmentWriter::create(
        FileIo::create(&store.join(&segment)).unwrap(),
        &schema,
        &RunMeta::default(),
    )
    .unwrap();
    writer.push_row(0.0, &[1.0]).unwrap();
    let status = RunStatus::Stopped(StopReason::Cancelled);
    let receipt = writer.finish(status.clone()).unwrap().0;
    let mut manifest = Manifest::default();
    manifest.upsert(Member {
        segment,
        status: Some(status),
        digest: Some(receipt.digest),
        ..Member::default()
    });
    StoreDir::new(&store).save_manifest(&manifest).unwrap();
    let output = common::compare(&store, &golden, &["--bless"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("stopped early"));
    assert!(!golden.exists());

    simulate(&dir, "csv", "complete.csv");
    let complete = dir.join("complete.rsr");
    std::fs::remove_file(complete.join(StoreDir::MANIFEST)).unwrap();
    let output = common::compare(&complete, &golden, &["--bless"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("has no manifest"));
    assert!(!golden.exists());
}

/// A golden is one result file, so a bless never writes a store.
#[test]
fn a_bless_into_a_results_store_golden_is_refused() {
    let dir = test_dir("rsr_bless_store_golden");
    simulate(&dir, "raw", "result.raw");
    let store = dir.join("result.rsr");
    let golden = dir.join("golden.rsr");
    let (code, stderr) =
        compare_status(&[store.to_str().unwrap(), golden.to_str().unwrap(), "--bless"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("a results store (.rsr) is the directory a run writes, not a golden file"),
        "{stderr}"
    );
    assert!(!golden.exists(), "nothing is written for a refused bless");
}
