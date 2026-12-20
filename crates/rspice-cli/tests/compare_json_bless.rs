//! Integration tests for `rspice compare --json --bless`.

mod common;

use common::test_dir;
use sha2::{Digest, Sha256};

fn digest(path: &std::path::Path) -> String {
    format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()))
}

use std::process::Command;

#[test]
fn json_bless_reports_accepted_mismatch_consistently() {
    let dir = test_dir("mismatch");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(&result, "time,V(OUT)\n0,1.0\n1e-6,2.5\n").unwrap();
    std::fs::write(&golden, "time,V(OUT)\n0,1.0\n1e-6,2.0\n").unwrap();
    let old = digest(&golden);

    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "compare",
            result.to_str().unwrap(),
            golden.to_str().unwrap(),
            "--json",
            "--bless",
        ])
        .output()
        .expect("run rspice");

    assert_eq!(
        output.status.code(),
        Some(0),
        "successful bless should exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "compare --json --bless should emit valid JSON: {err}; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(
        json["passed"].as_bool(),
        Some(true),
        "JSON passed must match the successful accepted outcome: {json}"
    );
    assert_eq!(
        json["comparison_passed"].as_bool(),
        Some(false),
        "raw comparison result should still be visible: {json}"
    );
    assert_eq!(
        json["accepted"].as_bool(),
        Some(true),
        "blessed mismatch should be marked accepted: {json}"
    );
    assert_eq!(
        json["blessed"].as_bool(),
        Some(true),
        "JSON should state that the mismatch was blessed: {json}"
    );
    assert_eq!(
        json["num_differences"].as_u64(),
        Some(1),
        "mismatch details should be preserved: {json}"
    );
    assert_eq!(
        std::fs::read_to_string(&golden).unwrap(),
        std::fs::read_to_string(&result).unwrap(),
        "successful bless should update the golden file"
    );

    let approved = &json["approval"];
    assert_eq!(approved["verified"], true);
    assert_eq!(approved["old_sha256"], old);
    assert_eq!(approved["new_sha256"], digest(&golden));
    assert_eq!(approved["projection"], "numeric");
    assert_eq!(approved["source_coverage"]["matched"]["count"], 1);
    let unchanged = common::compare(&result, &golden, &["--bless"]);
    assert!(unchanged.status.success());
    let unchanged: serde_json::Value = serde_json::from_slice(&unchanged.stdout).unwrap();
    assert_eq!(unchanged["blessed"], false);
    assert!(unchanged["approval"].is_null());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bootstrap_bless_reports_a_single_json_document_without_quiet() {
    let dir = test_dir("bootstrap_json");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(&result, "time,V(out)\n0,1\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("compare")
        .arg(&result)
        .arg(&golden)
        .args(["--json", "--bless"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["accepted"], true);
    assert_eq!(json["blessed"], true);
    assert_eq!(json["comparison_passed"], false);
    assert_eq!(json["approval"]["verified"], true);
    assert!(json["approval"]["old_sha256"].is_null());
    assert_eq!(json["approval"]["new_sha256"], digest(&golden));
    assert_eq!(
        std::fs::read(result).unwrap(),
        std::fs::read(golden).unwrap()
    );
}

#[test]
fn cross_format_bless_never_replaces_or_creates_a_mislabelled_golden() {
    let dir = test_dir("cross_format_bless");
    let csv = dir.join("source.csv");
    let raw = dir.join("source.raw");
    std::fs::write(&csv, "time,V(out)\n0,1\n").unwrap();
    let converted = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "convert"])
        .arg(&csv)
        .arg(&raw)
        .args(["--to", "raw"])
        .output()
        .unwrap();
    assert!(converted.status.success(), "{converted:?}");
    for existing in [false, true] {
        let golden = dir.join(format!("golden-{existing}.csv"));
        let original = b"time,V(out)\n0,2\n";
        if existing {
            std::fs::write(&golden, original).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "compare"])
            .arg(&raw)
            .arg(&golden)
            .arg("--bless")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        if existing {
            assert_eq!(std::fs::read(&golden).unwrap(), original);
        } else {
            assert!(!golden.exists());
        }
    }
}

#[test]
fn bless_requires_the_candidate_to_satisfy_its_own_variable_selection() {
    for existing in [false, true] {
        for json in [false, true] {
            for selector in ["missing", "x"] {
                let dir = test_dir("invalid_bless_selection");
                let result = dir.join("result.csv");
                let golden = dir.join("golden.csv");
                std::fs::write(&result, "time,V(x),I(x)\n0,1,2\n1,3,4\n").unwrap();
                let original = "time,V(x)\n0,9\n1,9\n";
                if existing {
                    std::fs::write(&golden, original).unwrap();
                }
                let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
                command
                    .args(["--quiet", "compare"])
                    .arg(&result)
                    .arg(&golden)
                    .args(["--bless", "--variables", selector]);
                if json {
                    command.arg("--json");
                }
                let output = command.output().unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(3),
                    "existing={existing}, json={json}, selector={selector}: {output:?}"
                );
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("cannot bless"),
                    "{output:?}"
                );
                if existing {
                    assert_eq!(std::fs::read_to_string(&golden).unwrap(), original);
                } else {
                    assert!(!golden.exists());
                }
            }
        }
    }
}

#[test]
fn bootstrap_bless_validates_interpolation_before_creating_a_golden() {
    for json in [false, true] {
        let dir = test_dir("invalid_bless_interpolation");
        let result = dir.join("result.csv");
        let golden = dir.join("golden.csv");
        std::fs::write(&result, "time,V(x)\n1,1\n0,0\n").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
        command
            .args(["--quiet", "compare"])
            .arg(&result)
            .arg(&golden)
            .args(["--bless", "--interpolate"]);
        if json {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("strictly increasing"));
        assert!(!golden.exists());
    }
}
