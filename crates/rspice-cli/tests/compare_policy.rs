mod common;

use common::{compare, quiet_json_errors, test_dir};
use serde_json::{Value, json};
use std::{fs, process::Output};

fn verdict(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["accepted"], code == 0);
    assert_eq!(doc["blessed"], false);
    doc
}

#[test]
fn windows_use_golden_coordinates_and_other_probes_keep_global_tolerances() {
    let dir = test_dir("policy-window");
    let result = dir.join("actual.csv");
    let golden = dir.join("golden.csv");
    let policy = dir.join("limits.toml");
    fs::write(&result, "time,V(a),I(b)\n0,80,1\n1,1.25,2\n2,2.5,2.125\n").unwrap();
    let old = "time,V(a),I(b)\n0,1,1\n1,1,2\n2,2,2\n";
    fs::write(&golden, old).unwrap();
    fs::write(
        &policy,
        r#"
schema_version = 1
required = ["I(b)"]
[[signal]]
name = "V(a)"
unit = "V"
axis_unit = "s"
start = 1
stop = 2
abstol = 0.5
reltol = 0
"#,
    )
    .unwrap();
    let check = |tol| {
        compare(
            &result,
            &golden,
            &[
                "--policy",
                policy.to_str().unwrap(),
                "--abstol",
                tol,
                "--reltol",
                "0",
            ],
        )
    };
    let doc = verdict(check("0.125"), 0);
    let a = &doc["checks"][0];
    assert_eq!(a["signal"], "V(a)");
    assert_eq!(a["unit"], "V");
    assert_eq!(a["axis_unit"], "s");
    assert_eq!(a["rule"], 1);
    assert_eq!(a["tested_range"], json!([1.0, 2.0]));
    assert_eq!(a["matched_points"], 2);
    assert_eq!(a["ignored_points"], 1);
    assert_eq!(a["max_abs_diff"], 0.5);
    assert_eq!(a["max_index"], 2);
    assert_eq!(a["max_coordinate"], 2.0);
    assert_eq!(doc["checks"][1]["abstol"], 0.125);
    let fail = verdict(check("0"), 3);
    assert_eq!(fail["checks"][1]["status"], "failed");
    assert_eq!(fail["differences"][0]["variable"], "I(b)");
    assert_eq!(fs::read_to_string(golden).unwrap(), old);
}

#[test]
fn rejected_rules_never_waive_missing_evidence_or_approve_a_reference() {
    let dir = test_dir("policy-missing");
    let result = dir.join("actual.csv");
    let golden = dir.join("golden.csv");
    let policy = dir.join("limits.toml");
    fs::write(&result, "time,V(a)\n0,0\n1,2\n").unwrap();
    fs::write(&golden, "time,V(a),I(b)\n0,0,0\n1,2,1\n").unwrap();
    for (rule, reason) in [
        ("name='I(b)'", "required signal"),
        ("name='V(a)'\nsection='DC'", "required signal"),
        ("name='V(a)'\nstart=2", "no overlapping samples"),
        ("name='V(a)'\nunit='A'", "signal unit"),
        ("name='V(a)'\naxis_unit='Hz'", "axis unit"),
    ] {
        fs::write(&policy, format!("schema_version=1\n[[signal]]\n{rule}")).unwrap();
        let doc = verdict(
            compare(
                &result,
                &golden,
                &["--policy", policy.to_str().unwrap(), "--ignore-missing"],
            ),
            3,
        );
        assert!(doc["problems"].to_string().contains(reason), "{doc}");
        assert!(
            doc["checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["status"] == "failed")
        );
    }
    let absent = dir.join("bootstrap.csv");
    let out = compare(
        &result,
        &absent,
        &["--policy", policy.to_str().unwrap(), "--bless"],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(!absent.exists());
}

#[test]
fn invalid_policy_reports_a_configuration_error_before_publication() {
    let dir = test_dir("policy-invalid");
    let result = dir.join("actual.csv");
    let policy = dir.join("limits.toml");
    let report = dir.join("report.xml");
    fs::write(&result, "time,V(a)\n0,1\n").unwrap();
    fs::write(&report, "old").unwrap();
    for problem in [
        "start=2\nstop=1",
        "abstol=-1",
        "reltol=nan",
        "start=inf",
        "misspelled=1",
        "[[signal]]\nname='V(a)'",
        "[[signal]]\nname='V(a)'\nsection='DC'",
    ] {
        fs::write(
            &policy,
            format!("schema_version=1\n[[signal]]\nname='V(a)'\n{problem}"),
        )
        .unwrap();
        let path = result.to_str().unwrap();
        let out = quiet_json_errors(&[
            "compare",
            path,
            path,
            "--json",
            "--policy",
            policy.to_str().unwrap(),
            "--report-format",
            "junit",
            "--report-file",
            report.to_str().unwrap(),
        ]);
        assert_eq!(out.status.code(), Some(78), "{problem}: {out:?}");
        assert!(out.stdout.is_empty());
        let doc: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(doc["error"]["category"], "configuration", "{doc}");
        assert_eq!(fs::read_to_string(&report).unwrap(), "old");
    }
}

#[test]
fn junit_and_json_share_fail_fast_cases_escaped_names_and_verdicts() {
    let dir = test_dir("policy-junit");
    let result = dir.join("actual.csv");
    let golden = dir.join("golden.csv");
    let report = dir.join("report.xml");
    let old = "time,V(a&b),I(c)\n0,1,1\n1,2,2\n";
    fs::write(&result, "time,V(a&b),I(c)\n0,3,1\n1,2,2\n").unwrap();
    fs::write(&golden, old).unwrap();
    let compare_to = |input, output: &std::path::Path| {
        compare(
            input,
            &golden,
            &[
                "--report-format",
                "junit",
                "--report-file",
                output.to_str().unwrap(),
                "--fail-fast",
            ],
        )
    };
    for (input, code) in [(&golden, 0), (&result, 3)] {
        let doc = verdict(compare_to(input, &report), code);
        let xml = fs::read_to_string(&report).unwrap();
        let tree = roxmltree::Document::parse(&xml).unwrap();
        let root = tree.root_element();
        let issues = if code == 0 { "0" } else { "1" };
        assert_eq!(root.attribute("tests"), Some("2"));
        assert_eq!(root.attribute("failures"), Some(issues));
        assert_eq!(root.attribute("skipped"), Some(issues));
        let cases: Vec<_> = tree
            .descendants()
            .filter(|e| e.has_tag_name("testcase"))
            .collect();
        assert_eq!(cases.len(), 2);
        for (i, case) in cases.iter().enumerate() {
            let check = &doc["checks"][i];
            assert_eq!(case.attribute("name"), check["signal"].as_str());
            let details = case
                .children()
                .find(|e| e.has_tag_name("system-out"))
                .unwrap()
                .text()
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(details).unwrap(), *check);
        }
    }
    assert_eq!(compare_to(&result, &golden).status.code(), Some(2));
    assert_eq!(fs::read_to_string(golden).unwrap(), old);
}
