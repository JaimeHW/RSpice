//! One concrete execution owns its checks, including any narrow waivers.
mod common;

use common::{run_rspice, test_dir};
use serde_json::Value;

fn run(deck: &str, options: &[&str], exit: i32) -> Value {
    let dir = test_dir("verification");
    let path = dir.join("test.cir");
    std::fs::write(&path, deck).unwrap();
    let mut args = vec!["run", path.to_str().unwrap(), "-q", "--summary", "-"];
    args.extend_from_slice(options);
    let output = run_rspice(&args);
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn allowances_do_not_hide_another_kind_of_failure() {
    let measurement = include_str!("fixtures/cli_release/meas_fail.cir");
    let both = measurement.replace(
        ".end",
        ".assert rail expr='V(out)' max=0.5 level=error\n.end",
    );
    for (flags, accept) in [
        (vec![], false),
        (vec!["--allow-nonfinite"], false),
        (vec!["--allow-failed-meas"], true),
        (vec!["--allow-nonfinite", "--allow-failed-meas"], true),
    ] {
        for (deck, should_pass) in [(measurement, accept), (both.as_str(), false)] {
            let doc = run(deck, &flags, if should_pass { 0 } else { 3 });
            let report = &doc["runs"][0];
            assert_eq!(doc["accepted"], should_pass);
            assert_eq!(doc["raw_passed"], false);
            assert_eq!(report["passed"], false);
            assert_eq!(report["accepted"], should_pass);
            assert_eq!(
                doc["waivers"]["allow_failed_meas"]["measurements"],
                usize::from(accept)
            );
            assert_eq!(doc["waivers"]["allow_nonfinite"]["analyses"], 0);
            assert_eq!(report["analyses"][0]["status"], "failed");
            assert_eq!(report["analyses"][0]["measurements"], 1);
            assert_eq!(
                report["analyses"][0]["id"],
                report["measurements"][0]["source"]["analysis_id"]
            );
            if deck == both {
                assert_eq!(doc["counts"]["failed_assertions"], 1);
                assert_eq!(
                    doc["assertions"][0]["source"]["analysis_id"],
                    report["analyses"][0]["id"]
                );
            }
        }
    }
}

#[test]
fn repeated_analyses_identify_each_evaluation_and_invocation() {
    let deck =
        include_str!("fixtures/cli_release/meas_pass.cir").replace(".end", ".tran 1n 5n\n.end");
    let first = run(&deck, &[], 0);
    let second = run(&deck, &[], 0);
    assert_ne!(first["run_id"], second["run_id"]);
    let result = &first["runs"][0];
    assert_eq!(result["analyses"], second["runs"][0]["analyses"]);
    assert_eq!(result["measurements"].as_array().unwrap().len(), 2);
    for index in 0..2 {
        let source = &result["measurements"][index]["source"];
        assert_eq!(source["analysis_id"], result["analyses"][index]["id"]);
        assert_eq!(source["occurrence"], index + 1);
    }
    assert_ne!(result["analyses"][0]["id"], result["analyses"][1]["id"]);
}

#[test]
fn fatal_stops_only_its_variant_and_releases_the_unused_output() {
    for reverse in [false, true] {
        for jobs in ["1", "2", "2"] {
            let dir = test_dir("fatal_variant");
            let mut deck = include_str!("fixtures/cli_release/parallel.cir").to_string();
            if reverse {
                deck = deck
                    .replace("violated=0", "violated=x")
                    .replace("violated=1", "violated=0")
                    .replace("violated=x", "violated=1");
            }
            std::fs::write(dir.join("parallel.cir"), deck).unwrap();
            std::fs::write(
                dir.join("trial.va"),
                include_str!("fixtures/cli_release/trial.va"),
            )
            .unwrap();
            let output = std::process::Command::new(env!("CARGO_BIN_EXE_rspice"))
                .current_dir(&*dir)
                .args([
                    "--error-format",
                    "json",
                    "run",
                    "parallel.cir",
                    "--summary",
                    "-",
                    "-o",
                    "wave.csv",
                    "-f",
                    "csv",
                    "-j",
                    jobs,
                ])
                .output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(3), "{stderr}");
            for line in stderr.lines() {
                serde_json::from_str::<Value>(line).unwrap_or_else(|_| panic!("not JSON: {line}"));
            }
            let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
            let good = &doc["runs"][usize::from(reverse)];
            let bad = &doc["runs"][usize::from(!reverse)];
            assert_eq!(good["accepted"], true);
            assert_eq!(good["hdl_failures"], 0);
            assert_eq!(bad["accepted"], false);
            assert_eq!(bad["hdl_failures"], 1);
            assert_eq!(doc["hdl_diagnostics"][0]["run"], bad["name"]);
            assert_eq!(
                doc["hdl_diagnostics"][0]["source"]["analysis_id"],
                bad["analyses"][0]["id"]
            );
            for i in 0..2 {
                assert_eq!(good["analyses"][i]["status"], "completed");
            }
            assert_eq!(bad["analyses"][0]["status"], "failed");
            assert_eq!(bad["analyses"][1]["status"], "skipped");
            assert!(
                bad["analyses"][1]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("$fatal")
            );
            assert_eq!(doc["outputs"].as_array().unwrap().len(), 3);
            let text = std::fs::read_to_string(dir.join("wave.hdl.log")).unwrap();
            let groups = text.split("=== ").skip(1).collect::<Vec<_>>();
            assert_eq!(groups.len(), 2, "{text}");
            let pass = groups[usize::from(reverse)];
            let fail = groups[usize::from(!reverse)];
            assert_eq!(pass.matches("passed").count(), 2);
            assert!(!pass.contains("trial failed"));
            assert_eq!(fail.matches("trial failed").count(), 1);
            assert!(!fail.contains("passed"));
        }
    }
}

#[test]
fn control_fatal_at_initialization_is_a_verification_failure() {
    let dir = test_dir("control_fatal");
    let deck = include_str!("fixtures/cli_release/fatal.cir")
        .split(".tran")
        .next()
        .unwrap();
    std::fs::write(
        dir.join("fatal.cir"),
        format!("{deck}.control\ntran 1n 15n\ntran 1n 18n\n.endc\n.end\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("trial.va"),
        include_str!("fixtures/cli_release/trial.va").replace("#2 ", "#0 "),
    )
    .unwrap();
    for extra in [&[][..], &["-o", "fatal.csv", "-f", "csv"]] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&*dir)
            .args(["run", "fatal.cir", "--summary", "-"])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["runs"][0]["accepted"], false);
        assert_eq!(doc["runs"][0]["analyses"].as_array().unwrap().len(), 1);
        assert_eq!(doc["runs"][0]["hdl_failures"], 1);
        assert_eq!(doc["hdl_diagnostics"][0]["severity"], "fatal");
        assert_eq!(doc["hdl_diagnostics"][0]["time"], 0.0);
    }
}

#[test]
fn observed_values_are_not_counted_as_verified_limits() {
    let dir = test_dir("classification");
    let path = dir.join("response.sp");
    let data = dir.join("meas.json");
    let source = include_str!("fixtures/cli_release/rc.sp").replace(
        ".END",
        ".meas tran checked max v(out) goal=5 tol=0.01\n.END",
    );
    std::fs::write(&path, source).unwrap();
    let output = run_rspice(&[
        "run",
        path.to_str().unwrap(),
        "--summary",
        "-",
        "--meas-file",
        data.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    let meas = common::read_json(&data);
    assert_eq!(doc["schema_version"], 7);
    assert_eq!(doc["counts"]["measured"], 2);
    assert_eq!(doc["counts"]["verified"], 1);
    assert_eq!(meas["measured"], 2);
    assert_eq!(meas["verified"], 1);
    for (i, unit) in ["V", "s", "V"].into_iter().enumerate() {
        let evaluation = if i == 2 { "verified" } else { "measured" };
        for row in [&doc["runs"][0]["measurements"][i], &meas["measurements"][i]] {
            assert_eq!(row["unit"], unit);
            assert_eq!(row["classification"], evaluation);
            assert_eq!(row["passed"], true);
        }
    }
}

#[test]
fn dynamic_datasets_and_named_waivers_are_distinct_ci_cases() {
    let dir = test_dir("dynamic_cases");
    let deck = dir.join("steps.cir");
    std::fs::write(&deck, "* repeated checks\nV1 out 0 1\nR1 out 0 1k\n.meas op same param='1' goal=2 tol=0.1\n.control\nop\nop\n.endc\n.end\n").unwrap();
    for format in ["junit", "tap"] {
        let file = dir.join(format);
        let output = run_rspice(&[
            "run",
            deck.to_str().unwrap(),
            "--allow-failed-meas",
            "--summary",
            "-",
            "--report-format",
            format,
            "--report-file",
            file.to_str().unwrap(),
        ]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        let rows = &doc["runs"][0]["measurements"];
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert_ne!(
            rows[0]["source"]["analysis_id"],
            rows[1]["source"]["analysis_id"]
        );
        assert_eq!(doc["runs"][0]["waived_measurements"], 2);
        let text = std::fs::read_to_string(file).unwrap();
        assert_eq!(
            text.matches("waived by --allow-failed-meas").count(),
            2,
            "{text}"
        );
        if format == "junit" {
            let xml = roxmltree::Document::parse(&text).unwrap();
            assert_eq!(xml.root_element().attribute("failures"), Some("0"));
            let classes = xml
                .descendants()
                .filter(|n| n.has_tag_name("testcase"))
                .map(|n| n.attribute("classname").unwrap())
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(classes.len(), 3, "{text}");
        } else {
            assert!(!text.contains("not ok "));
            assert!(text.contains("1..3"));
        }
    }
}

#[test]
fn adding_an_unrelated_scalar_does_not_renumber_an_existing_check() {
    let source = include_str!("fixtures/cli_release/twice.cir");
    let more = source.replace(".meas dc peak", ".meas dc other max v(out)\n.meas dc peak");
    let original = run(source, &[], 3);
    let extended = run(&more, &[], 3);
    for i in 0..2 {
        let first = &original["runs"][0]["measurements"][i];
        let second = &extended["runs"][0]["measurements"][2 * i + 1];
        assert_eq!(first["name"], "PEAK");
        assert_eq!(first["source"]["occurrence"], i + 1);
        assert_eq!(first, second);
    }
}
