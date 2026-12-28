//! The exit-status contract automation relies on.
//!
//! Every nonzero status is derived from one failure category, and for
//! anything the engine produced that category is the engine's own — so no
//! typed engine failure exits 1, which would tell automation nothing. The
//! published table lives in `crates/rspice-cli/README.md`.
//!
//! These tests drive a real deck or flag per category through the built
//! binary rather than constructing errors, because a code nothing reaches is
//! a code nobody can rely on.

mod common;

use common::{stderr_document as fatal_diagnostic, test_dir};

use std::process::Command;

fn run_rspice(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(args)
        .env_remove("RSPICE_OUTPUT_FORMAT")
        .env_remove("RSPICE_TEMPERATURE")
        .env_remove("RUST_LOG")
        .output()
        .expect("run rspice")
}

fn run_rspice_with_output_format_env(args: &[&str], format: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(args)
        .env("RSPICE_OUTPUT_FORMAT", format)
        .env_remove("RSPICE_TEMPERATURE")
        .output()
        .expect("run rspice")
}

fn run_rspice_with_envs(args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rspice"));
    cmd.args(args)
        .env_remove("RSPICE_OUTPUT_FORMAT")
        .env_remove("RSPICE_TEMPERATURE");
    for (name, value) in envs {
        cmd.env(name, value);
    }
    cmd.output().expect("run rspice")
}

fn run_rspice_in_dir(args: &[&str], cwd: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(cwd)
        .args(args)
        .env_remove("RSPICE_OUTPUT_FORMAT")
        .env_remove("RSPICE_TEMPERATURE")
        .output()
        .expect("run rspice")
}

const PASSING_DECK: &str = "* RC with a measurement that evaluates\n\
     V1 in 0 PULSE(0 5 0 1n 1n 1u 2u)\n\
     R1 in out 1k\n\
     C1 out 0 100p\n\
     .TRAN 1n 2u\n\
     .MEAS TRAN vmax MAX V(out)\n\
     .END\n";

const FAILING_MEAS_DECK: &str = "* RC with a measurement that cannot trigger\n\
     V1 in 0 PULSE(0 5 0 1n 1n 1u 2u)\n\
     R1 in out 1k\n\
     C1 out 0 100p\n\
     .TRAN 1n 2u\n\
     .MEAS TRAN never TRIG V(out) VAL=0.5 RISE=1 TARG V(out) VAL=9.9 RISE=1\n\
     .END\n";

#[test]
fn passing_measurements_exit_zero() {
    let dir = test_dir("pass");
    let deck = dir.join("pass.sp");
    std::fs::write(&deck, PASSING_DECK).expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_measurement_exits_three() {
    let dir = test_dir("meas_fail");
    let deck = dir.join("fail.sp");
    std::fs::write(&deck, FAILING_MEAS_DECK).expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "failed .MEAS must exit 3; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("NEVER"),
        "stderr should name the failed measurement: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn allow_failed_meas_restores_exit_zero() {
    let dir = test_dir("meas_allow");
    let deck = dir.join("fail.sp");
    std::fs::write(&deck, FAILING_MEAS_DECK).expect("write deck");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--allow-failed-meas",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Measurements for an analysis that never ran are failures, not skips.
#[test]
fn unevaluated_measurement_exits_three() {
    let dir = test_dir("unevaluated");
    let deck = dir.join("ac_meas.sp");
    std::fs::write(
        &deck,
        "* tran-only deck with an AC measurement\n\
         V1 in 0 PULSE(0 5 0 1n 1n 1u 2u)\n\
         R1 in out 1k\n\
         C1 out 0 100p\n\
         .TRAN 1n 2u\n\
         .MEAS AC gain MAX V(out)\n\
         .END\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "unevaluated .MEAS must exit 3; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Explicit requested modes still have to fail loudly for `.MEAS`
/// statements that their analysis did not evaluate.
#[test]
fn requested_mode_unevaluated_measurement_exits_three() {
    let dir = test_dir("requested_mode_unevaluated");
    let deck = dir.join("sparam_meas.sp");
    let summary = dir.join("summary.json");
    std::fs::write(
        &deck,
        "* s-parameter request with an unrelated transient measurement\n\
         R1 in out 50\n\
         R2 out 0 50\n\
         .AC LIN 1 1k 1k\n\
         .MEAS TRAN SHOULD_FAIL MAX V(out)\n\
         .END\n",
    )
    .expect("write deck");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--sparam",
        "in,0,out,0",
        "--summary",
        summary.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "requested mode must not skip failed .MEAS checks; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("SHOULD_FAIL"),
        "stderr should name the unevaluated measurement: {stderr}"
    );

    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&summary).expect("summary file"))
            .expect("valid json");
    assert_eq!(
        json["passed"], false,
        "summary verdict must fail for requested-mode measurement escape: {json}"
    );
    assert_eq!(
        json["runs"][0]["passed"], false,
        "per-run verdict must match failed requested-mode measurement: {json}"
    );
    assert!(
        json["runs"][0]["duration_secs"]
            .as_f64()
            .unwrap_or_default()
            > 0.0,
        "requested-mode run duration must be measured, not hardcoded to zero: {json}"
    );
    assert_eq!(
        json["runs"][0]["measurements"][0]["passed"], false,
        "unevaluated measurement must be recorded: {json}"
    );
    let waiver = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--sparam",
        "in,0,out,0",
        "--allow-failed-meas",
        "--summary",
        "-",
    ]);
    assert_eq!(waiver.status.code(), Some(3), "{waiver:?}");
    let summary: serde_json::Value = serde_json::from_slice(&waiver.stdout).unwrap();
    assert_eq!(summary["runs"][0]["accepted"], false);
    assert_eq!(summary["runs"][0]["waived_measurements"], 0);
    assert_eq!(summary["counts"]["missing"], 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parallel_status_lines_mark_measurement_failures() {
    let dir = test_dir("parallel_meas_status");
    let deck = dir.join("data_fail.sp");
    std::fs::write(
        &deck,
        "* .DATA expansion where every concrete run misses its GOAL\n\
         .param rbot=1k\n\
         V1 in 0 10\n\
         R1 in out 1k\n\
         R2 out 0 {rbot}\n\
         .data pts rbot\n\
         1k\n\
         2k\n\
         .enddata\n\
         .dc V1 10 10 1 sweep data=pts\n\
         .meas dc vout MAX V(out) GOAL=1 TOL=0.1\n\
         .end\n",
    )
    .expect("write deck");

    let output = run_rspice(&["run", deck.to_str().unwrap(), "--jobs", "2"]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "failed parallel measurements must exit 3; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("pts row 1:") && stdout.contains("pts row 2:"),
        "parallel status lines should mark each failed row, stdout: {stdout}"
    );
    assert!(
        stdout.contains("measurement(s) failed") && stdout.contains("VOUT"),
        "parallel status lines should name failed measurements, stdout: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Conflicting parallel voltage sources are a topology error. This must remain
/// a simulation failure even when the non-finite result escape hatch is enabled.
#[test]
fn conflicting_voltage_sources_are_a_simulation_error() {
    let dir = test_dir("singular");
    let deck = dir.join("vloop.sp");
    std::fs::write(
        &deck,
        "* conflicting parallel voltage sources\n\
         V1 a 0 5\n\
         V2 a 0 3\n\
         .op\n\
         .end\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(80),
        "singular OP must exit with the simulation category; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("matrix is singular") || stderr.contains("duplicate constraints"),
        "stderr should explain the singular topology: {stderr}"
    );

    // The non-finite export escape hatch must not mask topology failures.
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--allow-nonfinite",
    ]);
    assert_eq!(output.status.code(), Some(80));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fourier_ground_probe_exits_zero_without_panicking() {
    let dir = test_dir("four_ground");
    let deck = dir.join("four_ground.sp");
    std::fs::write(
        &deck,
        "* Fourier ground probe should be a zero-valued waveform\n\
         V1 in 0 SIN(0 1 1k)\n\
         R1 in 0 1k\n\
         .tran 10u 2m\n\
         .four 1k V(0)\n\
         .end\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "ground Fourier probe must not panic; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fourier_invalid_numeric_node_is_rejected_before_simulation() {
    let dir = test_dir("four_invalid_node");
    let deck = dir.join("four_invalid_node.sp");
    std::fs::write(
        &deck,
        "* Fourier invalid numeric node should fail cleanly\n\
         V1 in 0 SIN(0 1 1k)\n\
         R1 in 0 1k\n\
         .four 1k V(999)\n\
         .end\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(65),
        "invalid Fourier node must be a semantic input error, not a panic; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(".FOUR node '999' via V") && stderr.contains("undefined output symbols"),
        "stderr should retain the typed unavailable-output context: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_error_exits_sixty_five() {
    let dir = test_dir("parse");
    let deck = dir.join("broken.sp");
    std::fs::write(&deck, "* broken\nV1 in 0 1\n.tran nope 1m\n.end\n").expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(65));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_data_sweep_exits_sixty_five() {
    let dir = test_dir("bad_data");
    let deck = dir.join("bad_data.sp");
    std::fs::write(
        &deck,
        "* bad .DATA sweep\n\
         .param vdd=1 rl=1k\n\
         V1 in 0 {vdd}\n\
         R1 in 0 {rl}\n\
         .data corners vdd rl\n\
         1.0 1k\n\
         1.2\n\
         .enddata\n\
         .dc data=corners\n\
         .end\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(65),
        "malformed .DATA should be a parse error; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(".data corners") && stderr.contains("does not fill 2 columns"),
        "stderr should explain the malformed .DATA table: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn configured_batch_limit_rejects_multi_run_before_execution() {
    let dir = test_dir("bounded_multi_run");
    let deck = dir.join("bounded.sp");
    let config = dir.join("rspice.toml");
    std::fs::write(
        &deck,
        "* bounded multi-run\n\
         V1 in 0 1\n\
         R1 in 0 1k\n\
         .op\n\
         .alter second\n\
         V1 in 0 2\n\
         .end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[resources]\nmax_batch_runs = 1\n").expect("write config");

    let output = run_rspice(&[
        "--config",
        config.to_str().unwrap(),
        "--quiet",
        "run",
        deck.to_str().unwrap(),
    ]);

    assert_eq!(
        output.status.code(),
        Some(75),
        "resource rejection must retain its resource category; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("batch_runs limit exceeded: requested 2, limit 1"),
        "typed batch limit must reach the CLI: {stderr}"
    );
    assert!(
        stderr.contains("resources.max_batch_runs"),
        "operator guidance must name the config key: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn configured_worker_limit_rejects_excessive_explicit_parallelism() {
    let dir = test_dir("bounded_workers");
    let deck = dir.join("bounded.sp");
    let config = dir.join("rspice.toml");
    std::fs::write(
        &deck,
        "* bounded workers\n\
         V1 in 0 1\n\
         R1 in 0 1k\n\
         .op\n\
         .alter second\n\
         V1 in 0 2\n\
         .alter third\n\
         V1 in 0 3\n\
         .end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[resources]\nmax_parallel_workers = 2\n").expect("write config");

    let output = run_rspice(&[
        "--config",
        config.to_str().unwrap(),
        "--error-format",
        "json",
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--jobs",
        "3",
    ]);

    assert_eq!(
        output.status.code(),
        Some(75),
        "worker-policy rejection is a resource-limit outcome; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let diagnostic: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("structured diagnostic");
    assert_eq!(diagnostic["error"]["code"], "resource_limit");
    assert_eq!(diagnostic["error"]["resource"], "parallel_workers");
    assert_eq!(diagnostic["error"]["requested"], 3);
    assert_eq!(diagnostic["error"]["limit"], 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn automatic_parallelism_clamps_to_configured_worker_limit() {
    let dir = test_dir("automatic_worker_cap");
    let deck = dir.join("bounded.sp");
    let config = dir.join("rspice.toml");
    let summary = dir.join("summary.json");
    std::fs::write(
        &deck,
        "* automatic worker cap\n\
         V1 in 0 1\n\
         R1 in 0 1k\n\
         .op\n\
         .alter second\n\
         V1 in 0 2\n\
         .alter third\n\
         V1 in 0 3\n\
         .end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[resources]\nmax_parallel_workers = 1\n").expect("write config");

    let output = run_rspice(&[
        "--config",
        config.to_str().unwrap(),
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--jobs",
        "0",
        "--summary",
        summary.to_str().unwrap(),
    ]);

    assert_eq!(
        output.status.code(),
        Some(0),
        "automatic parallelism must clamp instead of failing; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&summary).expect("automatic worker summary"))
            .expect("valid summary");
    assert_eq!(report["execution"]["requested_jobs"], 0);
    assert_eq!(report["execution"]["workers"], 1);
    assert_eq!(report["resource_limits"]["max_parallel_workers"], 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resource_policy_applies_to_run_check_and_info_ingestion() {
    let dir = test_dir("bounded_frontends");
    let deck = dir.join("bounded.sp");
    let config = dir.join("rspice.toml");
    std::fs::write(&deck, "* exceeds eight bytes\nV1 in 0 1\n.op\n.end\n").expect("write deck");
    std::fs::write(&config, "[resources]\nmax_netlist_bytes = 8\n").expect("write config");

    for subcommand in ["run", "check", "info"] {
        let output = run_rspice(&[
            "--config",
            config.to_str().unwrap(),
            "--quiet",
            "--error-format",
            "json",
            subcommand,
            deck.to_str().unwrap(),
        ]);
        assert_eq!(
            output.status.code(),
            Some(75),
            "{subcommand} must apply the same ingestion policy; stdout: {}; stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value =
            serde_json::from_slice(&output.stderr).expect("typed resource failure");
        assert_eq!(json["error"]["category"], "resource_limit");
        assert_eq!(json["error"]["resource"], "netlist_bytes");
        assert_eq!(json["error"]["limit"], 8);
        assert!(json["error"]["requested"].as_u64().unwrap() > 8);
        // An unchanged retry cannot succeed until the budget or workload changes.
        assert_eq!(json["error"]["retryable"], false);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("netlist_bytes limit exceeded"),
            "{subcommand} must preserve typed resource diagnostics"
        );
        // Said first as the desktop app says it.
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("; a deck can be at most 8 bytes."),
            "{subcommand} says the refusal in the app's words: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resource_environment_override_takes_precedence_over_config_file() {
    let dir = test_dir("bounded_env_override");
    let deck = dir.join("bounded.sp");
    let config = dir.join("rspice.toml");
    std::fs::write(
        &deck,
        "* bounded multi-run\nV1 in 0 1\nR1 in 0 1k\n.op\n.alter second\nV1 in 0 2\n.end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[resources]\nmax_batch_runs = 4\n").expect("write config");

    let output = run_rspice_with_envs(
        &[
            "--config",
            config.to_str().unwrap(),
            "--quiet",
            "run",
            deck.to_str().unwrap(),
        ],
        &[("RSPICE_MAX_BATCH_RUNS", "1")],
    );

    assert_eq!(output.status.code(), Some(75));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("batch_runs limit exceeded: requested 2, limit 1")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A run that goes past a limit while it runs says so as the desktop app
/// does, then in the engine's words.
#[test]
fn a_limit_a_run_goes_past_reads_as_the_app_says_it() {
    let dir = test_dir("flattened_limit");
    let deck = dir.join("divider.sp");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in mid 1k\nR2 mid 0 1k\n.op\n.end\n",
    )
    .expect("write deck");

    let output = run_rspice_with_envs(
        &["--quiet", "run", deck.to_str().unwrap()],
        &[("RSPICE_MAX_FLATTENED_ELEMENTS", "2")],
    );

    assert_eq!(output.status.code(), Some(75));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "This circuit has more than 2 devices with its subcircuits expanded; a circuit can \
             have at most 2. (flattened_elements limit exceeded"
        ),
        "{stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_step_point_fails_the_command_without_truncated_success() {
    let dir = test_dir("bad_step_point");
    let deck = dir.join("bad_step_point.sp");
    std::fs::write(
        &deck,
        "* bad .STEP point\n\
         V1 in 0 1\n\
         D1 in 0 dmod\n\
         .model dmod D\n\
         .step D1 list 1 2\n\
         .end\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);

    assert_eq!(
        output.status.code(),
        Some(80),
        "failed .STEP point must fail the command; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr_upper = stderr.to_ascii_uppercase();
    assert!(
        stderr_upper.contains(".STEP RUN-") && stderr_upper.contains("(DEVICE D1 = 1) PREFLIGHT"),
        "stderr should identify the failed step point: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_env_output_format_exits_seventy_eight() {
    let dir = test_dir("bad_env_output_format");
    let deck = dir.join("divider.sp");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");
    let out = dir.join("out.raw");

    let output = run_rspice_with_output_format_env(
        &[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
        "definitely-not-a-format",
    );

    assert_eq!(
        output.status.code(),
        Some(78),
        "bad RSPICE_OUTPUT_FORMAT must be a config error; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("output.format") && stderr.contains("definitely-not-a-format"),
        "stderr should name the invalid configured format: {stderr}"
    );
    assert!(
        !out.exists(),
        "invalid format must not write fallback raw output"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_env_temperature_exits_seventy_eight() {
    let dir = test_dir("bad_env_temperature");
    let deck = dir.join("divider.sp");
    let out = dir.join("out.raw");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");

    let output = run_rspice_with_envs(
        &[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
        &[("RSPICE_TEMPERATURE", "not-a-number")],
    );

    assert_eq!(
        output.status.code(),
        Some(78),
        "bad RSPICE_TEMPERATURE must be a config error; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("RSPICE_TEMPERATURE") && stderr.contains("not-a-number"),
        "stderr should name the invalid environment variable: {stderr}"
    );
    assert!(
        !out.exists(),
        "invalid temperature must stop before writing output"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_config_output_format_exits_seventy_eight() {
    let dir = test_dir("bad_config_output_format");
    let deck = dir.join("divider.sp");
    let config = dir.join("rspice.toml");
    let out = dir.join("out.raw");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[output]\nformat = 'definitely-not-a-format'\n")
        .expect("write config");

    let output = run_rspice(&[
        "--config",
        config.to_str().unwrap(),
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);

    assert_eq!(
        output.status.code(),
        Some(78),
        "bad config output.format must be a config error; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("output.format") && stderr.contains("definitely-not-a-format"),
        "stderr should name the invalid configured format: {stderr}"
    );
    assert!(
        !out.exists(),
        "invalid format must not write fallback raw output"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_project_config_exits_seventy_eight() {
    let dir = test_dir("bad_project_config");
    let deck = dir.join("divider.sp");
    let out = dir.join("out.csv");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");
    std::fs::write(dir.join(".rspicerc"), "[output\nformat = 'csv'\n").expect("write config");

    let output = run_rspice_in_dir(
        &["--quiet", "run", "divider.sp", "-o", "out.csv", "-f", "csv"],
        &dir,
    );

    assert_eq!(
        output.status.code(),
        Some(78),
        "malformed project .rspicerc must be a config error; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(".rspicerc"),
        "stderr should name the project config: {stderr}"
    );
    assert!(!out.exists(), "bad project config must not write output");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_config_unknown_key_exits_seventy_eight() {
    let dir = test_dir("unknown_config_key");
    let deck = dir.join("divider.sp");
    let config = dir.join("rspice.toml");
    let out = dir.join("out.raw");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[output]\nformt = 'csv'\n").expect("write config");

    let output = run_rspice(&[
        "--config",
        config.to_str().unwrap(),
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);

    assert_eq!(
        output.status.code(),
        Some(78),
        "unknown config keys must be config errors; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("formt"),
        "stderr should name the unknown key: {stderr}"
    );
    assert!(!out.exists(), "unknown config key must not write output");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_config_invalid_numeric_exits_seventy_eight() {
    let dir = test_dir("bad_config_numeric");
    let deck = dir.join("divider.sp");
    let config = dir.join("rspice.toml");
    let out = dir.join("out.raw");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[simulation]\nreltol = -1.0\n").expect("write config");

    let output = run_rspice(&[
        "--config",
        config.to_str().unwrap(),
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);

    assert_eq!(
        output.status.code(),
        Some(78),
        "invalid numeric config values must be config errors; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("reltol"),
        "stderr should name the invalid numeric field: {stderr}"
    );
    assert!(
        !out.exists(),
        "invalid numeric config must not write output"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_config_still_applies_environment_overrides() {
    let dir = test_dir("explicit_config_env");
    let deck = dir.join("divider.sp");
    let config = dir.join("rspice.toml");
    let out = dir.join("result.txt");
    std::fs::write(
        &deck,
        "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");
    std::fs::write(&config, "[output]\nformat = 'raw'\n").expect("write config");

    let output = run_rspice_with_envs(
        &[
            "--config",
            config.to_str().unwrap(),
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
        &[("RSPICE_OUTPUT_FORMAT", "csv")],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "env override over explicit --config should succeed; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let body = std::fs::read_to_string(&out).expect("read output");
    assert!(
        body.starts_with("signal,value"),
        "RSPICE_OUTPUT_FORMAT=csv must override explicit config raw format: {body}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn check_json_warning_only_valid_matches_non_strict_exit_code() {
    let dir = test_dir("check_warning_json");
    let deck = dir.join("current_only.sp");
    std::fs::write(
        &deck,
        "* current-source-only floating node warning\nI1 n 0 1m\n.op\n.end\n",
    )
    .expect("write deck");

    let output = run_rspice(&["--quiet", "check", "--json", deck.to_str().unwrap()]);

    assert_eq!(
        output.status.code(),
        Some(0),
        "warning-only non-strict check should exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "valid JSON stdout expected: {err}; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(
        json["valid"], true,
        "non-strict JSON verdict must match exit code: {json}"
    );
    assert_eq!(
        json["strict_valid"], false,
        "strict_valid should still reflect warnings: {json}"
    );
    assert!(
        json["warnings"]
            .as_array()
            .is_some_and(|warnings| !warnings.is_empty()),
        "warning-only fixture should report warnings: {json}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_input_exits_sixty_six() {
    let output = run_rspice(&["--quiet", "run", "definitely_missing_deck.sp"]);
    assert_eq!(output.status.code(), Some(66));
}

#[test]
fn json_errors_publish_stable_automation_contract() {
    let output = run_rspice(&[
        "--quiet",
        "--error-format",
        "json",
        "run",
        "definitely_missing_json_error_deck.sp",
    ]);
    assert_eq!(output.status.code(), Some(66));
    assert!(output.stdout.is_empty(), "fatal JSON belongs on stderr");

    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|error| {
        panic!(
            "stderr must be exactly one JSON document: {error}; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(json["schema_version"], 2);
    assert_eq!(json["tool"]["name"], "rspice");
    assert_eq!(json["tool"]["commit"], env!("RSPICE_BUILD_COMMIT"));
    assert_eq!(json["error"]["code"], "input_not_found");
    assert_eq!(json["error"]["category"], "input_not_found");
    assert_eq!(json["error"]["retryable"], false);
    assert_eq!(json["error"]["exit_code"], 66);
}

#[test]
fn json_logs_are_correlated_newline_delimited_records() {
    let dir = test_dir("json_logs");
    let deck = dir.join("op.sp");
    std::fs::write(
        &deck,
        "* observable run\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n",
    )
    .expect("write deck");

    let output = run_rspice(&[
        "--log-level",
        "info",
        "--log-format",
        "json",
        "run",
        deck.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let records = String::from_utf8(output.stderr)
        .expect("UTF-8 logs")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("one JSON log record"))
        .collect::<Vec<_>>();
    assert!(
        !records.is_empty(),
        "info-level run must emit diagnostic logs"
    );
    assert!(records.iter().all(|record| record["run_id"].is_string()));
    assert!(records.iter().all(|record| record["timestamp"].is_string()));
    assert!(records.iter().any(|record| {
        record["message"]
            .as_str()
            .is_some_and(|message| message.contains("Loading netlist"))
    }));

    let _ = std::fs::remove_dir_all(&dir);
}

/// --timeout stops a long transient at the next safe point and exits with
/// the GNU timeout convention (124).
#[test]
fn timeout_exits_one_twenty_four() {
    let dir = test_dir("timeout");
    let deck = dir.join("slow.sp");
    let config = dir.join("rspice.toml");
    let summary = dir.join("summary.json");
    // 100 simulated seconds of a 1kHz sine at 1ns steps: far longer than
    // the 1-second budget on any machine.
    std::fs::write(
        &deck,
        "* long transient\n\
         V1 in 0 SIN(0 1 1k)\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .tran 1n 100\n\
         .end\n",
    )
    .expect("write deck");
    // This fixture intentionally exceeds production defaults so it tests
    // runtime cancellation rather than the retained-value limit.
    std::fs::write(&config, "[resources]\nmax_result_values = 500000000005\n")
        .expect("write config");

    let start = std::time::Instant::now();
    let output = run_rspice(&[
        "--config",
        config.to_str().unwrap(),
        "--quiet",
        "--error-format",
        "json",
        "run",
        deck.to_str().unwrap(),
        "--timeout",
        "1",
        "--summary",
        summary.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(124),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(30),
        "timeout must stop the run promptly"
    );

    // Machine-readable stderr is one record per line: the warnings come first (this run's
    // results store warns that the run likely outgrows its volume), the fatal record last.
    let records: Vec<serde_json::Value> = String::from_utf8(output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let (fatal, warnings) = records.split_last().unwrap();
    assert!(
        warnings
            .iter()
            .all(|record| record["schema"] == "rspice.diagnostic"),
        "{records:?}"
    );
    assert_eq!(fatal["error"]["category"], "timeout");
    let summary = common::read_json(&summary);
    assert_eq!(summary["status"], "timed_out");
    let runs = summary["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "one failed transient: {summary}");
    assert_eq!(runs[0]["error_details"]["category"], "timeout");
    assert_eq!(runs[0]["error_details"]["code"], "timed_out");
    assert_eq!(runs[0]["error_details"]["analysis"], "Transient");
    assert_eq!(runs[0]["error"], fatal["error"]["message"]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The --summary JSON verdict agrees with the exit code.
#[test]
fn summary_json_carries_the_verdict() {
    let dir = test_dir("summary");
    let deck = dir.join("fail.sp");
    std::fs::write(&deck, FAILING_MEAS_DECK).expect("write deck");
    let summary = dir.join("summary.json");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--summary",
        summary.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(3));

    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&summary).expect("summary file"))
            .expect("valid json");
    assert_eq!(
        json["passed"], false,
        "summary verdict must match exit code"
    );
    assert_eq!(
        json["runs"][0]["passed"], false,
        "per-run verdict must match failed measurement"
    );
    assert_eq!(json["tool"]["name"], "rspice");
    assert_eq!(json["tool"]["commit"], env!("RSPICE_BUILD_COMMIT"));
    assert_eq!(json["schema_version"], 7);
    assert_eq!(json["status"], "failed");
    // A deck with no output keeps no results store.
    assert_eq!(json["stores"], serde_json::json!([]));
    assert_eq!(json["counts"]["runs"], 1);
    assert_eq!(json["counts"]["failed_measurements"], 1);
    assert_eq!(json["execution"]["workers"], 1);
    assert!(json["resource_limits"]["max_result_values"].is_number());
    assert_eq!(
        json["runs"][0]["measurements"][0]["passed"], false,
        "failed measurement recorded: {json}"
    );
    assert_eq!(json["assertions"], serde_json::json!([]));
    assert_eq!(json["hdl_diagnostics"], serde_json::json!([]));

    let _ = std::fs::remove_dir_all(&dir);
}

/// RC with τ = 1 µs charged by a 1 V step: an ERROR-level `.ASSERT` on
/// V(out) ≤ 0.5 is violated from τ·ln 2 to the stop time. The run completes
/// and keeps its results, the summary lists the violation, and the process
/// exits 3; a WARNING-level card is reported only.
#[test]
fn an_error_level_assertion_violation_exits_3_and_the_summary_lists_it() {
    let dir = test_dir("assertion");
    let deck = |level: &str| {
        format!(
            "* rc\nV1 in 0 PULSE(0 1 0 1p 1p 1 2)\nR1 in out 1k\nC1 out 0 1n\n\
             .options reltol=1e-6\n.tran 1n 2u\n\
             .ASSERT a EXPR='V(out)' MAX=0.5 LEVEL={level} MESSAGE='out above half'\n.end\n"
        )
    };
    let path = dir.join("rc.sp");
    std::fs::write(&path, deck("ERROR")).expect("write deck");
    let summary = dir.join("summary.json");
    let csv = dir.join("rc.csv");

    let output = run_rspice(&[
        "run",
        path.to_str().unwrap(),
        "-o",
        csv.to_str().unwrap(),
        "--summary",
        summary.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(csv.is_file(), "the run keeps its results");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("a (error, tran): 1 violation, first [693.14")
            && stdout.contains(", open)")
            && stdout.contains("out above half"),
        "the text report ends with the violated assertion: {stdout}"
    );

    let json = common::read_json(&summary);
    assert_eq!(json["passed"], false);
    assert_eq!(json["counts"]["assertions"], 1);
    assert_eq!(json["counts"]["failed_assertions"], 1);
    let assertion = &json["assertions"][0];
    assert_eq!(assertion["name"], "a");
    assert_eq!(assertion["analysis"], "tran");
    assert_eq!(assertion["level"], "error");
    assert_eq!(assertion["target"], "V(out)");
    assert_eq!(assertion["line"], 7);
    assert_eq!(assertion["passed"], false);
    let violations = assertion["violations"].as_array().expect("violations");
    assert_eq!(violations.len(), 1, "{json}");
    let start = violations[0]["start"].as_f64().expect("a start");
    let tau_ln2 = 1.0e-6 * std::f64::consts::LN_2;
    assert!((start - tau_ln2).abs() <= 0.05e-9, "{start:e}");
    assert_eq!(violations[0]["end"], serde_json::Value::Null);
    assert_eq!(violations[0]["open"], true);

    std::fs::write(&path, deck("WARNING")).expect("write deck");
    let output = run_rspice(&[
        "--quiet",
        "run",
        path.to_str().unwrap(),
        "--summary",
        summary.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0), "a warning is reported only");
    let json = common::read_json(&summary);
    assert_eq!(json["passed"], true);
    assert_eq!(
        json["assertions"][0]["violations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A vector file whose last two expected outputs fall after the stop time:
/// they are not checked, the text report says so in a row of its own, the
/// summary carries how many and the first of their times, and the run still
/// passes, since a sample nobody could check is a warning, not a violation.
#[test]
fn expected_outputs_after_the_stop_time_are_a_warning_row_and_a_typed_summary_field() {
    let dir = test_dir("after_stop");
    std::fs::write(
        dir.join("late.vec"),
        "radix 1 1\nvname a y\nio i o\ntunit ns\nvih 1.8\nvil 0\ntrise 1\n\
         0 0 0\n10 1 X\n15 1 1\n25 1 1\n30 1 0\n",
    )
    .expect("write the vector file");
    std::fs::write(
        dir.join("late.sp"),
        "* vec late\nr1 a y 1\nr2 y 0 1meg\n.vec 'late.vec'\n.tran 0.1n 20n\n.end\n",
    )
    .expect("write deck");

    let output = run_rspice_in_dir(&["run", "late.sp", "--summary", "summary.json"], &dir);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "late.vec (warning, tran): 2 expected-output samples after the transient's stop \
             time 2e-8 s are not checked; the first is on the row at late.vec:11"
        ),
        "the text report names the unchecked samples: {stdout}"
    );

    let json = common::read_json(&dir.join("summary.json"));
    assert_eq!(json["passed"], true);
    // The vector file's checks are one report and the warning another, of
    // the same name; only the warning carries the field.
    let reports = json["assertions"].as_array().expect("assertions");
    let [checked, late] = [false, true].map(|warning| {
        reports
            .iter()
            .find(|report| {
                report["name"] == "late.vec" && report["after_stop"].is_null() != warning
            })
            .unwrap_or_else(|| panic!("the vector file's reports: {json}"))
    });
    assert_eq!(checked["passed"], true);
    assert_eq!(late["level"], "warning");
    assert_eq!(late["after_stop"]["count"], 2);
    let first = late["after_stop"]["first_time"].as_f64().expect("a time");
    assert!((first - 25.0e-9).abs() < 1.0e-21, "{first:e}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn output_write_failure_is_an_output_commit_failure_and_not_a_success_summary() {
    let dir = test_dir("output_write_io");
    let deck = dir.join("op.sp");
    std::fs::write(
        &deck,
        "* op output failure\n\
         V1 out 0 1\n\
         R1 out 0 1k\n\
         .op\n\
         .end\n",
    )
    .expect("write deck");
    let unwritable_output = dir.join("output-directory");
    std::fs::create_dir(&unwritable_output).expect("create output directory");
    let summary = dir.join("summary.json");

    let output = run_rspice(&[
        "run",
        deck.to_str().unwrap(),
        "-o",
        unwritable_output.to_str().unwrap(),
        "--summary",
        summary.to_str().unwrap(),
    ]);

    assert_eq!(
        output.status.code(),
        Some(73),
        "a run whose results could not be published must exit with the output-commit code; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("Simulation complete"),
        "failed output write must not print completion: {stdout}"
    );
    if summary.exists() {
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&summary).expect("summary file"))
                .expect("valid json");
        assert_eq!(json["passed"], false, "summary must not pass: {json}");
        assert!(
            json["outputs"]
                .as_array()
                .is_none_or(|outputs| outputs.is_empty()),
            "summary must not list unwritten artifacts: {json}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Failed measurements still land in report files alongside the bad exit
/// status, and the run-level testcase carries the same failed verdict so CI
/// dashboards and shell checks agree.
#[test]
fn failed_measurement_marks_run_verdict_in_machine_reports() {
    let dir = test_dir("reports");
    let deck = dir.join("fail.sp");
    std::fs::write(&deck, FAILING_MEAS_DECK).expect("write deck");
    let junit = dir.join("report.xml");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--report-format",
        "junit",
        "--report-file",
        junit.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(3));

    let xml = std::fs::read_to_string(&junit).expect("read junit report");
    assert!(
        xml.contains("failures=\"2\""),
        "JUnit report should count the failed run verdict and measurement: {xml}"
    );
    assert!(
        xml.contains("Run verification failed"),
        "JUnit report should mark the run-level testcase failed: {xml}"
    );
    assert!(
        xml.contains("Measurement failed"),
        "JUnit report should carry the failure element: {xml}"
    );

    let tap = dir.join("report.tap");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--report-format",
        "tap",
        "--report-file",
        tap.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(3));

    let tap = std::fs::read_to_string(&tap).expect("read tap report");
    assert!(
        tap.contains("not ok 1 - fail"),
        "TAP report should mark the run-level testcase failed: {tap}"
    );
    assert!(
        tap.contains("Run verification failed"),
        "TAP report should explain the run verdict failure: {tap}"
    );
    assert!(
        tap.contains("not ok 2 - NEVER"),
        "TAP report should still include the failed measurement: {tap}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

//=============================================================================
// One exit code per failure category
//
// The categories below are reachable from a deck or a flag, so each gets an
// end-to-end test through the built binary. Three are not covered here:
//
// - `materialization` is reachable — a deck whose analysis card set is
//   coordinate-dependent produces one — and is driven end to end by
//   `tests/step_cartesian.rs`, where the `.STEP` fixtures already live.
// - `result_schema` is an internal consistency failure no authored deck can
//   produce; it is covered by `rspice-core`'s `simulation_error_contract`,
//   and its exit code by `exit_code_for`'s own table test.
// - `solver` needs a deck that defeats every convergence aid the engine
//   applies, which is a moving target: pinning one here would make this suite
//   fail for the wrong reason whenever the aids improve. Its descriptor is
//   pinned in `rspice-core` and its code in `cli::error`. `convergence` is
//   driven by a deck that has no solution at all, which no aid can change.
//
// `cancellation` needs a real interrupt; its sibling path is covered by
// `--timeout` rather than by sending a signal from a test.
//=============================================================================

/// The machine-readable diagnostic a failing invocation printed.
/// Run one deck and return its fatal diagnostic with the observed status.
fn run_json(dir: &std::path::Path, name: &str, deck: &str, extra: &[&str]) -> serde_json::Value {
    let path = dir.join(name);
    std::fs::write(&path, deck).expect("write deck");
    let path_text = path.to_str().expect("utf-8 deck path").to_owned();
    let mut args = vec!["--error-format", "json", "--quiet", "run", &path_text];
    args.extend_from_slice(extra);
    let output = run_rspice(&args);
    let mut diagnostic = fatal_diagnostic(&output);
    diagnostic["observed_exit_code"] = serde_json::json!(output.status.code());
    diagnostic
}

#[test]
fn capability_refusals_exit_sixty_nine_with_their_token() {
    let dir = test_dir("category_capability");

    // A netlist construct the grammar recognizes and declines to lower.
    let parsed = run_json(
        &dir,
        "ydevice.sp",
        "* Y-device family with no model program\n\
         V1 in 0 1\n\
         R1 in 0 1k\n\
         YDELAY delay1 2 0 1 0 TD=10N\n\
         .op\n\
         .end\n",
        &[],
    );
    assert_eq!(parsed["observed_exit_code"], 69);
    assert_eq!(parsed["error"]["category"], "capability");
    assert_eq!(parsed["error"]["code"], "unsupported_capability");
    assert_eq!(
        parsed["error"]["capability"],
        "netlist.xyce.ydevice.no_model_program"
    );
    assert_eq!(
        parsed["error"]["line"], 4,
        "a refusal must carry the line it was authored on: {parsed}"
    );

    // A device the elaborator understands and this build cannot stamp.
    let elaborated = run_json(
        &dir,
        "ltra.sp",
        "* RLGC LTRA with shunt conductance\n\
         V1 in 0 1\n\
         O1 in 0 out 0 rgline\n\
         .model rgline LTRA R=1 G=1e-3 L=1n C=1p LEN=1\n\
         Rl out 0 50\n\
         .op\n\
         .end\n",
        &[],
    );
    assert_eq!(elaborated["observed_exit_code"], 69);
    assert_eq!(elaborated["error"]["category"], "capability");
    assert_eq!(
        elaborated["error"]["capability"],
        "device.ltra.rlgc_conductance"
    );

    // An analysis that understands the device and does not cover it.
    let analysis = run_json(
        &dir,
        "pz.sp",
        "* pole-zero with a distributed line\n\
         V1 in 0 1\n\
         T1 in 0 out 0 Z0=50 TD=1n\n\
         R1 out 0 50\n\
         .pz in 0 out 0 vol pz\n\
         .end\n",
        &[],
    );
    assert_eq!(analysis["observed_exit_code"], 69);
    assert_eq!(analysis["error"]["capability"], "analysis.pz.device");

    let _ = std::fs::remove_dir_all(&dir);
}

/// An instance parameter the device does not read is named once and ignored,
/// and the deck runs, as QSPICE runs it ("Ignoring unknown instance parameter
/// "WW" of device M1."). The parameters each device reads stay quiet.
#[test]
fn an_unknown_instance_parameter_is_named_and_the_deck_runs() {
    let dir = test_dir("unknown_instance_parameter");
    let path = dir.join("unknown.sp");
    std::fs::write(
        &path,
        "* unknown instance parameters\n\
         VD d 0 5\n\
         VG g 0 2\n\
         M1 d g 0 0 nm ww=10u l=1u w=2u nf=1 ad=1p icvds=1\n\
         .model nm nmos level=1 vto=1 kp=20u\n\
         D1 d a dm foo=3 area=2 pj=1u\n\
         R1 a 0 1k\n\
         .model dm d is=1e-14\n\
         Q1 d g e qm bar=1 area=1 dtemp=1\n\
         R2 e 0 1k\n\
         .model qm npn bf=100\n\
         J1 d g s jm baz=1 area=1 temp=30\n\
         R3 s 0 1k\n\
         .model jm njf vto=-2\n\
         Z1 d g z zm qux=1 area=1 m=1\n\
         R4 z 0 1k\n\
         .model zm nmf vto=-2\n\
         .op\n\
         .end\n",
    )
    .unwrap();
    let output = run_rspice(&["run", path.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for (param, device) in [
        ("WW", "M1"),
        ("FOO", "D1"),
        ("BAR", "Q1"),
        ("BAZ", "J1"),
        ("QUX", "Z1"),
    ] {
        let line = format!("Ignoring unknown instance parameter \"{param}\" of device {device}.");
        assert_eq!(stderr.matches(&line).count(), 1, "{line}: {stderr}");
    }
    assert_eq!(
        stderr
            .matches("Ignoring unknown instance parameter")
            .count(),
        5,
        "{stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A resistor, a capacitor and an inductor name what they do not read too.
/// The ratings a part carries for its reader are known and stay quiet.
#[test]
fn an_unknown_parameter_of_a_resistor_capacitor_or_inductor_is_named() {
    let dir = test_dir("unknown_passive_parameter");
    let path = dir.join("unknown.sp");
    std::fs::write(
        &path,
        "* unknown passive parameters\n\
         V1 a 0 5\n\
         R1 a 0 1k quux=1 tc1=1m pwr=0.25\n\
         C1 a 0 1n corge=1 ic=0 rser=1 irms=2\n\
         L1 a b 1u r=5 rser=1 ipk=3\n\
         R2 b 0 1k\n\
         .op\n\
         .end\n",
    )
    .unwrap();
    let output = run_rspice(&["run", path.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let named = stderr
        .lines()
        .filter_map(|line| line.split_once("Ignoring unknown instance parameter "))
        .map(|(_, named)| named)
        .collect::<Vec<_>>();
    assert_eq!(
        named,
        [
            "\"QUUX\" of device R1.",
            "\"CORGE\" of device C1.",
            "\"R\" of device L1.",
        ],
        "{stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Refuse any missing required analysis before solving its siblings. A deck
/// that names no analysis at all still gets its operating point.
#[test]
fn a_deck_naming_unrun_analyses_is_a_capability_refusal() {
    let dir = test_dir("category_unrun_analysis");
    let body = "* divider\nVin in 0 1\nR1 in out 1k\nR2 out 0 1k\n";
    for card in [".matex -1u 1m", ".trannoise 0 1m"] {
        let output = dir.join("unrun.raw");
        let refused = run_json(
            &dir,
            "unrun.sp",
            &format!("{body}{card}\n.end\n"),
            &["-o", output.to_str().unwrap()],
        );
        assert_eq!(refused["observed_exit_code"], 69, "{refused}");
        assert_eq!(refused["error"]["capability"], "analysis.unrun_card");
        assert_eq!(refused["error"]["line"], 5, "{refused}");
        assert!(!output.exists(), "a refused deck publishes nothing");
    }

    let output = dir.join("unrun.raw");
    let refused = run_json(
        &dir,
        "mixed.sp",
        &format!("{body}.ac dec 2 1k 10k\n.stateye\n.end\n"),
        &["-o", output.to_str().unwrap()],
    );
    assert_eq!(refused["observed_exit_code"], 69, "{refused}");
    assert_eq!(refused["error"]["line"], 6);
    assert!(!output.exists());
    let path = dir.join("runs.sp");
    std::fs::write(&path, format!("{body}.end\n")).unwrap();
    let implicit = run_rspice(&["run", path.to_str().unwrap()]);
    assert!(implicit.status.success(), "{implicit:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A Newton failure the engine names a digital edge for is still a
/// convergence failure: it exits 82 with its iteration count, and its message
/// carries the edge and the converter. `bn` has no solution once `n` is
/// driven above 1 V, so the run fails on the D/A ramp after `din` rises
/// whatever aid the engine applies.
#[test]
fn a_newton_failure_at_a_digital_edge_exits_eighty_two_naming_the_edge() {
    let dir = test_dir("category_convergence_edge");
    let diagnostic = run_json(
        &dir,
        "edge.cir",
        "* a d/a step into a node with no solution above 1 V\n\
         vin ain 0 pulse(0 1 10n 1p 1p 100n 200n)\n\
         a0 [ain] [din] adc1\n\
         .model adc1 adc_bridge(in_low=0.4 in_high=0.6)\n\
         a1 [din] [q] dac1\n\
         .model dac1 dac_bridge(out_low=0 out_high=3.3 t_rise=1e-12 t_fall=1e-12)\n\
         rq q n 20\n\
         bn n 0 i = v(n) > 1 ? 1 : 0\n\
         .tran 1n 20n\n\
         .end\n",
        &[],
    );
    assert_eq!(diagnostic["observed_exit_code"], 82, "{diagnostic}");
    assert_eq!(diagnostic["error"]["category"], "convergence");
    assert_eq!(diagnostic["error"]["code"], "convergence_error");
    assert!(diagnostic["error"]["iterations"].is_u64(), "{diagnostic}");
    let message = diagnostic["error"]["message"]
        .as_str()
        .expect("the diagnostic has a message")
        .to_lowercase();
    for expected in [
        "convergence failed after",
        "follows an accepted digital edge on net `din`",
        "into converter a1 (dac_bridge:",
    ] {
        assert!(
            message.contains(expected),
            "missing `{expected}`: {message}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same refusal reached through a `.DC` card rather than a `.OP` one.
///
/// The DC sweep used to stringify whatever the engine returned, so this deck
/// exited 80 while the `.OP` spelling of it exited 69 - one refusal, two
/// statuses, decided by which card happened to name it.
#[test]
fn a_dc_sweep_keeps_the_engine_category_of_what_refused_it() {
    let dir = test_dir("dc_sweep_capability");
    let diagnostic = run_json(
        &dir,
        "ltra_dc.sp",
        "* RLGC LTRA with shunt conductance, swept\n\
         V1 in 0 1\n\
         O1 in 0 out 0 rgline\n\
         .model rgline LTRA R=1 G=1e-3 L=1n C=1p LEN=1\n\
         Rl out 0 50\n\
         .dc V1 0 1 0.5\n\
         .end\n",
        &[],
    );

    assert_eq!(
        diagnostic["observed_exit_code"], 69,
        "a refusal a DC sweep raised is still a capability refusal: {diagnostic}"
    );
    assert_eq!(diagnostic["error"]["category"], "capability");
    assert_eq!(diagnostic["error"]["code"], "unsupported_capability");
    assert_eq!(
        diagnostic["error"]["capability"],
        "device.ltra.rlgc_conductance"
    );
    assert_eq!(
        diagnostic["error"]["analysis"], "DC Sweep",
        "the refusal must still name the analysis that raised it: {diagnostic}"
    );
    // The engine's own detail text is what the user reads, before and after
    // the category stopped being re-decided here.
    assert!(
        diagnostic["error"]["message"]
            .as_str()
            .is_some_and(|message| message
                .contains("neither ngspice nor Xyce defines an RLGC line with shunt conductance")),
        "the engine's detail must survive to the diagnostic: {diagnostic}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Every advanced analysis shares one error map, so typing it types them all:
/// HB, PSS, Monte Carlo, and both S-parameter routes. `.HB` is the spelling
/// driven here because its refusal is a device the analysis declines to stamp.
#[test]
fn an_advanced_analysis_keeps_the_engine_category_of_what_refused_it() {
    let dir = test_dir("hb_capability");
    let supported_deck = "* HB supports ordinary Gummel-Poon electrical equations\n\
         V1 in 0 SIN(0 0.5 1e6)\n\
         Vcc vcc 0 5\n\
         R1 in b 1k\n\
         Rc vcc c 1k\n\
         Q1 c b 0 npnmod\n\
         .model npnmod NPN LEVEL=1 IS=1e-16 BF=100\n\
         .hb 1e6\n\
         .end\n";
    let supported_path = dir.join("hb_bjt.sp");
    std::fs::write(&supported_path, supported_deck).expect("write supported HB deck");
    let supported = run_rspice(&[
        "--error-format",
        "json",
        "--quiet",
        "run",
        supported_path.to_str().expect("UTF-8 deck path"),
    ]);
    assert!(
        supported.status.success(),
        "ordinary Gummel-Poon HB must run: {}",
        String::from_utf8_lossy(&supported.stderr)
    );

    // A diode's high-injection knee is outside the exact HB junction law, an
    // explicit engine boundary.
    let diagnostic = run_json(
        &dir,
        "hb_diode_high_injection.sp",
        &supported_deck.replace(
            ".hb 1e6",
            "D1 c 0 dmod\n.model dmod D(IS=1e-14 IKF=1m)\n.hb 1e6",
        ),
        &[],
    );
    assert_eq!(
        diagnostic["observed_exit_code"], 69,
        "a device HB declines to stamp is a capability refusal: {diagnostic}"
    );
    assert_eq!(diagnostic["error"]["category"], "capability");
    assert_eq!(diagnostic["error"]["code"], "unsupported_capability");
    assert_eq!(diagnostic["error"]["capability"], "analysis.hb.device");
    assert_eq!(
        diagnostic["error"]["analysis"], "HB",
        "the refusal must still name the analysis that raised it: {diagnostic}"
    );
    assert!(
        diagnostic["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("diodes requiring high-injection")),
        "the engine's detail must survive to the diagnostic: {diagnostic}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The periodic family - `.PSS`, `.PAC`, `.PNOISE`, `.ENVELOPE` - shares one
/// error map, so typing it types all four. `.PSS` is the spelling driven here
/// because it is the carrier the other three linearize around, so it is the
/// one card of the family a deck can raise on its own.
#[test]
fn a_periodic_analysis_keeps_the_engine_category_of_what_refused_it() {
    let dir = test_dir("pss_capability");
    let diagnostic = run_json(
        &dir,
        "ltra_pss.sp",
        "* RLGC LTRA with shunt conductance, under a periodic steady state\n\
         V1 in 0 SIN(0 1 1e6)\n\
         O1 in 0 out 0 rgline\n\
         .model rgline LTRA R=1 G=1e-3 L=1n C=1p LEN=1\n\
         Rl out 0 50\n\
         .pss FUND=1e6\n\
         .end\n",
        &[],
    );

    assert_eq!(
        diagnostic["observed_exit_code"], 69,
        "a refusal a periodic analysis raised is still a capability refusal: {diagnostic}"
    );
    assert_eq!(diagnostic["error"]["category"], "capability");
    assert_eq!(diagnostic["error"]["code"], "unsupported_capability");
    assert_eq!(
        diagnostic["error"]["capability"],
        "device.ltra.rlgc_conductance"
    );
    assert_eq!(
        diagnostic["error"]["analysis"], "PSS",
        "the refusal must still name the analysis that raised it: {diagnostic}"
    );
    assert!(
        diagnostic["error"]["message"]
            .as_str()
            .is_some_and(|message| message
                .contains("neither ngspice nor Xyce defines an RLGC line with shunt conductance")),
        "the engine's detail must survive to the diagnostic: {diagnostic}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The same refusal reached while resolving a `--node`-style flag rather than
/// while running an analysis.
///
/// A flag is resolved by elaborating the deck, which is where an authored
/// construct this build declines is refused; stringifying that refusal exited
/// 80 purely because a flag asked for the node map first.
#[test]
fn a_resolved_node_flag_keeps_the_engine_category_of_what_refused_it() {
    let dir = test_dir("node_resolution_capability");
    let diagnostic = run_json(
        &dir,
        "ltra_sens.sp",
        "* RLGC LTRA with shunt conductance, behind a node-resolving flag\n\
         .param R1=1\n\
         V1 in 0 1\n\
         O1 in 0 out 0 rgline\n\
         .model rgline LTRA R=1 G=1e-3 L=1n C=1p LEN=1\n\
         Rl out 0 50\n\
         .op\n\
         .end\n",
        &["--sens-output", "out", "--sens-param", "R1"],
    );

    assert_eq!(
        diagnostic["observed_exit_code"], 69,
        "a refusal raised while resolving a flag is still a capability refusal: {diagnostic}"
    );
    assert_eq!(diagnostic["error"]["category"], "capability");
    assert_eq!(diagnostic["error"]["code"], "unsupported_capability");
    assert_eq!(
        diagnostic["error"]["capability"],
        "device.ltra.rlgc_conductance"
    );
    assert_eq!(
        diagnostic["error"]["analysis"], "Node Resolution",
        "the refusal must still name the step that raised it: {diagnostic}"
    );
    assert!(
        diagnostic["error"]["message"]
            .as_str()
            .is_some_and(|message| message
                .contains("neither ngspice nor Xyce defines an RLGC line with shunt conductance")),
        "the engine's detail must survive to the diagnostic: {diagnostic}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unreadable_checkpoint_version_exits_seventy_six() {
    let dir = test_dir("category_persistence");
    let checkpoint = dir.join("future.chk");
    std::fs::write(
        &checkpoint,
        "RSPICE-CHECKPOINT 4294967295\nfingerprint 0x0\ntime 0\n",
    )
    .expect("write checkpoint");

    let diagnostic = run_json(
        &dir,
        "resume.sp",
        "* resume from an incompatible checkpoint\n\
         V1 in 0 PULSE(0 5 0 1n 1n 1u 2u)\n\
         R1 in out 1k\n\
         C1 out 0 100p\n\
         .tran 1n 2u\n\
         .end\n",
        &["--resume", checkpoint.to_str().unwrap()],
    );

    assert_eq!(diagnostic["observed_exit_code"], 76);
    assert_eq!(diagnostic["error"]["category"], "persistence");
    assert_eq!(diagnostic["error"]["code"], "persistence_incompatible");
    assert!(
        diagnostic["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("4294967295")),
        "the diagnostic must name the version it found: {diagnostic}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_output_symbol_the_result_cannot_supply_exits_eighty_three() {
    let dir = test_dir("category_signal");
    let diagnostic = run_json(
        &dir,
        "acsave.sp",
        "* AC result has no device-observable registry\n\
         V1 in 0 AC 1\n\
         R1 in out 1k\n\
         C1 out 0 100p\n\
         .ac dec 5 1 1meg\n\
         .save @Mdriver[Id]\n\
         .end\n",
        &[],
    );

    assert_eq!(diagnostic["observed_exit_code"], 83);
    assert_eq!(diagnostic["error"]["category"], "signal_unavailable");
    assert_eq!(diagnostic["error"]["code"], "requested_signal_unavailable");
    assert!(
        diagnostic["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("@Mdriver[Id]")),
        "the authored spelling must survive to the diagnostic: {diagnostic}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A mixed deck whose HDL half ends with `report`.
fn hdl_report_deck(dir: &std::path::Path, report: &str) -> std::path::PathBuf {
    let model = dir.join("hdl_check.va");
    std::fs::write(
        &model,
        format!(
            "`timescale 1ns/1ns\n\
             module hdl_check(p, n);\n\
             \x20 inout p, n;\n\
             \x20 electrical p, n;\n\
             \x20 initial begin #2 $display(\"checking\"); #3 {report} end\n\
             \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
             endmodule\n"
        ),
    )
    .expect("write model");
    let deck = dir.join("hdl_check.cir");
    std::fs::write(
        &deck,
        format!(
            "* HDL self-check\nx1 p 0 hdl_check\nrp p 0 1k\n.va \"{}\" hdl_check\n.tran 1n 20n\n.end\n",
            model.display().to_string().replace('\\', "/")
        ),
    )
    .expect("write deck");
    deck
}

/// A design's `$error` or `$fatal` fails the run the
/// way a failed `.MEAS` does, while `$warning` and `$finish` do not.
#[test]
fn an_hdl_error_or_fatal_exits_three() {
    for (tag, report, code) in [
        ("hdl_error", "$error(\"mismatch %0d\", 7);", 3),
        ("hdl_fatal", "$fatal(1, \"boom\");", 3),
        ("hdl_warning", "$warning(\"careful\");", 0),
        ("hdl_finish", "$finish(1);", 0),
    ] {
        let dir = test_dir(tag);
        let deck = hdl_report_deck(&dir, report);
        let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{report}: stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn a_failed_energy_checksum_exits_three_and_keeps_its_error_line() {
    let dir = test_dir("efficiency-checksum");
    let deck = dir.join("gain.cir");
    std::fs::write(&deck, include_str!("fixtures/cli_release/efficiency.cir")).unwrap();
    let output = run_rspice(&["run", deck.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(
        stderr.contains("Error: the devices' energies") && stderr.contains("xspice"),
        "{stderr}"
    );
}

#[test]
fn every_reachable_category_has_a_distinct_status_and_never_exits_one() {
    // A cross-check over the codes this suite proves reachable: they must all
    // differ, and none may be the general-error 1 automation cannot act on.
    let reachable = [
        ("netlist", 65),
        ("input_not_found", 66),
        ("capability", 69),
        ("output_commit", 73),
        ("resource_limit", 75),
        ("persistence", 76),
        ("configuration", 78),
        ("simulation", 80),
        ("convergence", 82),
        ("signal_unavailable", 83),
        ("materialization", 85),
        ("timeout", 124),
    ];
    let mut seen = std::collections::BTreeMap::new();
    for (category, code) in reachable {
        assert_ne!(code, 1, "category {category} must not exit 1");
        assert!(
            seen.insert(code, category).is_none(),
            "category {category} shares exit {code} with {:?}",
            seen.get(&code)
        );
    }
}
