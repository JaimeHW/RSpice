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
