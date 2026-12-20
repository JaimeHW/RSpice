//! `--timings`: the JSON phase report of `run` and `check`, and the promise
//! that asking for it changes no result file.

mod common;

use common::test_dir;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

const OP_DECK: &str =
    "* timings op\nV1 in 0 1\nR1 in out 1k\nD1 out 0 DX\n.model DX D(IS=1e-14)\n.op\n.end\n";

fn invoke(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn run_and_check_reserve_every_input_before_publishing_timings() {
    let dir = test_dir("timing_inputs");
    let deck = "* includes\n.include child.inc\n.lib models.lib tt\nV1 out 0 {supply}\nR1 out 0 {load}\n.op\n.end\n";
    let sources = [
        ("deck.cir", deck),
        ("child.inc", ".param supply=2\n"),
        ("models.lib", "* lib\n.lib tt\n.param load=1k\n.endl tt\n"),
        ("settings.toml", "# config\n"),
    ];
    for (name, text) in sources {
        std::fs::write(dir.join(name), text).unwrap();
    }
    for command in ["run", "check"] {
        let attempt = |path: &str| {
            invoke(
                &dir,
                &[
                    "--config",
                    "settings.toml",
                    command,
                    "deck.cir",
                    "--timings",
                    path,
                ],
            )
        };
        passed(&attempt("time.json"));
        for (name, text) in sources {
            let output = attempt(&format!("./{name}"));
            assert_eq!(
                output.status.code(),
                Some(2),
                "{command} {name}: {output:?}"
            );
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), text);
        }
        #[cfg(windows)]
        assert_eq!(attempt("CHILD.INC").status.code(), Some(2));
    }
}

#[test]
fn report_failure_preserves_the_prior_group_and_the_first_cause() {
    let dir = test_dir("timing_group");
    let deck = dir.join("deck.cir");
    let source = include_str!("fixtures/cli_release/op.cir");
    std::fs::write(&deck, source).unwrap();
    let attempt = |destination: &str| {
        invoke(
            &dir,
            &[
                "--error-format",
                "json",
                "run",
                "deck.cir",
                "--timings",
                "time.json",
                "--report-file",
                "report.xml",
                "--report-format",
                "junit",
                "--meas-file",
                destination,
                "--summary",
                "receipt.json",
                "-o",
                "deck.csv",
                "-f",
                "csv",
            ],
        )
    };
    passed(&attempt("meas.json"));
    let prior = common::read_json(&dir.join("receipt.json"));
    assert_eq!(prior["passed"], true);
    assert_eq!(
        common::read_json(&dir.join("time.json"))["run_id"],
        prior["run_id"]
    );
    let old = ["time.json", "report.xml", "meas.json", "receipt.json"]
        .map(|name| (dir.join(name), std::fs::read(dir.join(name)).unwrap()));
    for failed in [false, true] {
        if failed {
            std::fs::write(
                &deck,
                source.replace(".end", ".meas op wrong param='1' goal=2 tol=0.1\n.end"),
            )
            .unwrap();
        }
        let output = attempt("missing/meas.json");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Simulation complete"));
        assert_eq!(
            output.status.code(),
            Some(if failed { 3 } else { 73 }),
            "{output:?}"
        );
        let doc: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_ne!(doc["run_id"], prior["run_id"]);
        let error = &doc["error"];
        if failed {
            assert_eq!(error["category"], "verification");
            assert!(error["message"].as_str().unwrap().contains("WRONG"));
        }
        let publication = &error["publication"];
        assert_eq!(publication["code"], "output_commit_failed");
        assert_eq!(publication["exit_code"], 73);
        assert!(publication["path"].as_str().unwrap().contains("meas.json"));
        assert_eq!(
            publication["independent_outputs"],
            serde_json::json!(["deck.csv"])
        );
        for (path, bytes) in &old {
            assert_eq!(std::fs::read(path).unwrap(), *bytes, "{path:?}");
            assert!(rspice_output::stale_artifacts(path).unwrap().is_empty());
        }
    }
}

#[test]
fn timing_destinations_do_not_compete_with_generated_files() {
    let dir = test_dir("timing_files");
    std::fs::write(dir.join("deck.cir"), TRAN_DECK).unwrap();
    for arguments in [
        &["-o", "same"][..],
        &["--checkpoint", "same"],
        &["--resume", "same"],
        &["--summary", "same"],
        &["--report-format", "junit", "--report-file", "same"],
        &["--meas-file", "same"],
        &[
            "-o",
            "wave.csv",
            "--report-format",
            "junit",
            "--report-file",
            "wave.hdl.log",
        ],
    ] {
        let mut args = vec!["run", "deck.cir", "--timings", "./same"];
        args.extend_from_slice(arguments);
        let output = invoke(&dir, &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        for name in ["same", "wave.csv", "wave.hdl.log"] {
            assert!(!dir.join(name).exists(), "{name}");
        }
    }
}

#[test]
fn timings_on_parse_failure_can_only_create_a_fresh_file() {
    let dir = test_dir("timing_parse_error");
    let broken = "Rbad\n";
    std::fs::write(
        dir.join("deck.cir"),
        "* error\n.include bad.inc\n.op\n.end\n",
    )
    .unwrap();
    std::fs::write(dir.join("bad.inc"), broken).unwrap();
    for command in ["run", "check"] {
        let expected = invoke(&dir, &[command, "deck.cir"]);
        assert!(!expected.status.success());
        let alias = invoke(&dir, &[command, "deck.cir", "--timings", "bad.inc"]);
        assert_eq!(alias.status, expected.status, "{alias:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("bad.inc")).unwrap(),
            broken
        );
        let fresh = format!("{command}.json");
        let recorded = invoke(&dir, &[command, "deck.cir", "--timings", &fresh]);
        assert_eq!(recorded.status, expected.status, "{recorded:?}");
        assert_front_end(&read_report(&dir.join(fresh)), command);
    }
}

#[test]
fn timing_write_failure_cannot_announce_a_passing_summary() {
    let dir = test_dir("timing_summary");
    std::fs::write(dir.join("deck.cir"), OP_DECK).unwrap();
    let output = invoke(
        &dir,
        &[
            "run",
            "deck.cir",
            "--summary",
            "-",
            "--timings",
            "missing/time.json",
        ],
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("\"passed\": true"));
}

#[test]
fn timing_timeout_cannot_damage_a_dependency() {
    let dir = test_dir("timing_timeout");
    let dependency = "* include\n";
    std::fs::write(dir.join("child.inc"), dependency).unwrap();
    std::fs::write(
        dir.join("deck.cir"),
        format!(
            "* timeout\n.include child.inc\n{}\n{OP_DECK}",
            "* slow\n".repeat(100_000)
        ),
    )
    .unwrap();
    let output = invoke(
        &dir,
        &[
            "run",
            "deck.cir",
            "--timeout",
            "0.000001",
            "--timings",
            "child.inc",
        ],
    );
    assert!(matches!(output.status.code(), Some(2 | 124)), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("child.inc")).unwrap(),
        dependency
    );
}

const TRAN_DECK: &str = "* timings tran\nV1 in 0 PULSE(0 1 0 1u 1u 5u 10u)\nR1 in out 1k\n\
C1 out 0 1n\nD1 out 0 DX\n.model DX D(IS=1e-14 CJO=1p)\n.tran 0.1u 20u\n.end\n";

fn rspice(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(args)
        .output()
        .expect("run rspice")
}

fn passed(output: &Output) {
    assert!(
        output.status.success(),
        "rspice failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Run `deck` writing a rawfile to `raw`, with `--timings timings` when given.
fn run(deck: &Path, raw: &Path, timings: Option<&Path>) -> Output {
    let mut args = vec![
        "run".as_ref(),
        deck.as_os_str(),
        "-q".as_ref(),
        "-o".as_ref(),
        raw.as_os_str(),
    ];
    if let Some(timings) = timings {
        args.push("--timings".as_ref());
        args.push(timings.as_os_str());
    }
    rspice(&args)
}

fn read_report(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).expect("timings report written");
    serde_json::from_str(&text).expect("timings report is JSON")
}

fn seconds(document: &Value, key: &str) -> f64 {
    let value = document[key]
        .as_f64()
        .unwrap_or_else(|| panic!("`{key}` is a number of seconds in {document:#}"));
    assert!(value >= 0.0, "`{key}` is negative in {document:#}");
    value
}

fn count(document: &Value, key: &str) -> u64 {
    document[key]
        .as_u64()
        .unwrap_or_else(|| panic!("`{key}` is a count in {document:#}"))
}

fn assert_front_end(report: &Value, command: &str) {
    assert_eq!(report["schema"], "rspice-timings/1");
    assert_eq!(report["command"], command);
    for key in [
        "total_wall_s",
        "expand_s",
        "parse_s",
        "preflight_s",
        "flatten_s",
        "build_s",
        "output_s",
    ] {
        seconds(report, key);
    }
    assert!(seconds(report, "total_wall_s") > 0.0);
}

#[test]
fn an_op_run_reports_its_phases_and_newton_iterations() {
    let dir = test_dir("timings_op");
    let deck = dir.join("op.cir");
    std::fs::write(&deck, OP_DECK).unwrap();
    let timings = dir.join("timings.json");
    let output = run(&deck, &dir.join("op.raw"), Some(&timings));
    passed(&output);

    let report = read_report(&timings);
    assert_front_end(&report, "run");
    assert!(count(&report, "circuit_builds") >= 1, "{report:#}");
    let op = &report["operating_point"];
    assert!(count(op, "solves") >= 1, "{report:#}");
    assert!(count(op, "newton_iterations") >= 1, "{report:#}");
    seconds(op, "wall_s");
    assert!(report["transient"].is_null(), "{report:#}");

    let analyses = report["analyses"].as_array().expect("analyses array");
    assert_eq!(analyses.len(), 1, "{report:#}");
    assert_eq!(analyses[0]["analysis"], "op");
    seconds(&analyses[0], "wall_s");
    assert!(seconds(&report, "output_s") > 0.0, "the rawfile was timed");
}

#[test]
fn linear_sensitivity_counts_one_forward_and_transpose_solve_per_frequency() {
    let dir = test_dir("timings_sens");
    std::fs::write(dir.join("sens.cir"),
        "two rows\nV1 in 0 AC 1\nR1 in out 1k\nC1 out 0 1n\n.sens V(out) R1 C1 AC LIN 3 1 10\n.end\n"
    ).unwrap();
    passed(&invoke(
        &dir,
        &[
            "run",
            "sens.cir",
            "--timings",
            "time.json",
            "--no-store",
            "-q",
        ],
    ));
    let report = read_report(&dir.join("time.json"));
    for record in [&report, &report["analyses"][0]] {
        let work = &record["linear_sensitivity"];
        assert_eq!(count(work, "forward_solves"), 3);
        assert_eq!(count(work, "transpose_solves"), 3);
    }
}

#[test]
fn a_transient_run_reports_its_stepping_phases_and_counts() {
    let dir = test_dir("timings_tran");
    let deck = dir.join("tran.cir");
    std::fs::write(&deck, TRAN_DECK).unwrap();
    let timings = dir.join("timings.json");
    passed(&run(&deck, &dir.join("tran.raw"), Some(&timings)));

    let report = read_report(&timings);
    assert_front_end(&report, "run");
    let transient = &report["transient"];
    assert_eq!(count(transient, "runs"), 1, "{report:#}");
    for key in [
        "wall_s",
        "device_evaluation_s",
        "matrix_assembly_s",
        "linear_solve_s",
        "factor_s",
        "solve_s",
        "certificate_s",
        "convergence_check_s",
        "residual_proof_s",
        "truncation_s",
        "output_s",
        "other_s",
    ] {
        seconds(transient, key);
    }
    assert!(seconds(transient, "wall_s") > 0.0, "{report:#}");
    assert!(count(transient, "accepted_steps") >= 20, "{report:#}");
    count(transient, "rejected_steps");
    assert!(count(transient, "newton_iterations") >= count(transient, "accepted_steps"));
    assert!(
        count(transient, "factorizations") + count(transient, "refactorizations") >= 1,
        "{report:#}"
    );
    // The transient's initial operating point is counted there.
    assert!(
        count(&report["operating_point"], "solves") >= 1,
        "{report:#}"
    );
    let analyses = report["analyses"].as_array().expect("analyses array");
    assert_eq!(analyses.len(), 1, "{report:#}");
    assert_eq!(analyses[0]["analysis"], "tran");
    assert_eq!(count(&analyses[0]["transient"], "runs"), 1);
    // The transient publishes its rawfile through its own path.
    assert!(seconds(&report, "output_s") > 0.0, "the rawfile was timed");
    assert!(seconds(&analyses[0], "output_s") > 0.0, "{report:#}");
}

#[test]
fn result_files_are_byte_identical_with_and_without_timings() {
    let dir = test_dir("timings_identical");
    for (name, text) in [("op", OP_DECK), ("tran", TRAN_DECK)] {
        let deck = dir.join(format!("{name}.cir"));
        std::fs::write(&deck, text).unwrap();
        let plain = dir.join(format!("{name}_plain.raw"));
        let timed = dir.join(format!("{name}_timed.raw"));
        passed(&run(&deck, &plain, None));
        passed(&run(&deck, &timed, Some(&dir.join(format!("{name}.json")))));
        assert_eq!(
            std::fs::read(&plain).unwrap(),
            std::fs::read(&timed).unwrap(),
            "{name}: --timings changed the rawfile"
        );
    }
}

#[test]
fn check_reports_the_front_end_without_analyses() {
    let dir = test_dir("timings_check");
    let deck = dir.join("op.cir");
    std::fs::write(&deck, OP_DECK).unwrap();
    let timings = dir.join("check.json");
    passed(&rspice(&[
        "check".as_ref(),
        deck.as_os_str(),
        "-q".as_ref(),
        "--timings".as_ref(),
        timings.as_os_str(),
    ]));
    let report = read_report(&timings);
    assert_front_end(&report, "check");
    assert!(report.get("analyses").is_none(), "{report:#}");
}

#[test]
fn a_dash_writes_the_report_to_stderr() {
    let dir = test_dir("timings_stderr");
    let deck = dir.join("op.cir");
    std::fs::write(&deck, OP_DECK).unwrap();
    let output = rspice(&[
        "run".as_ref(),
        deck.as_os_str(),
        "-q".as_ref(),
        "--timings".as_ref(),
        "-".as_ref(),
    ]);
    passed(&output);
    let stderr = String::from_utf8(output.stderr).expect("utf-8 stderr");
    let start = stderr.find('{').expect("a JSON document on stderr");
    let report: Value = serde_json::from_str(&stderr[start..]).expect("stderr report is JSON");
    assert_front_end(&report, "run");
}

#[test]
fn help_points_to_timings_and_the_manual_describes_every_key() {
    for command in ["run", "check"] {
        let output = rspice(&[command.as_ref(), "--help".as_ref()]);
        passed(&output);
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(help.contains("--timings"));
        assert!(!help.contains("device_evaluation_s"));
    }
    let dir = test_dir("timings_manual");
    let deck = dir.join("rc.cir");
    std::fs::write(
        &deck,
        "RC\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1u\n.tran 10u 1m\n.end\n",
    )
    .unwrap();
    let path = dir.join("timings.json");
    passed(&run(&deck, &dir.join("rc.raw"), Some(&path)));
    let manual = include_str!("../README.md")
        .split_once("### Phase timings")
        .unwrap()
        .1
        .split_once("### ")
        .unwrap()
        .0;
    fn verify(value: &Value, manual: &str) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| verify(item, manual)),
            Value::Object(fields) => {
                for (key, field) in fields {
                    assert!(manual.contains(&format!("`{key}`")), "manual missing {key}");
                    verify(field, manual);
                }
            }
            _ => {}
        }
    }
    verify(&read_report(&path), manual);
}
