//! Wide comparisons retain exact identity, selection order and mismatch locations.
mod common;

use common::test_dir;
use std::path::Path;
use std::process::{Command, Output};

fn compare(result: &Path, golden: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "compare"])
        .arg(result)
        .arg(golden)
        .args(["--json", "--abstol", "0", "--reltol", "0"])
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn wide_reordered_signals_and_explicit_selections_keep_their_identity_and_order() {
    const COUNT: usize = 1500;
    let dir = test_dir("wide_signal_index");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    let table = |reverse: bool, changed: bool| {
        let indices: Vec<_> = if reverse {
            (0..COUNT).rev().collect()
        } else {
            (0..COUNT).collect()
        };
        let mut header = String::from("time");
        let mut row = String::from("0");
        for index in indices {
            let name = if reverse {
                format!("v(N{index})")
            } else {
                format!("V(n{index})")
            };
            header.push_str(&format!(",{name}"));
            let value = index + usize::from(changed && matches!(index, 17 | 1498));
            row.push_str(&format!(",{value}"));
        }
        format!("{header}\n{row}\n")
    };
    std::fs::write(&result, table(false, false)).unwrap();
    std::fs::write(&golden, table(true, false)).unwrap();
    let selectors = (0..COUNT)
        .rev()
        .flat_map(|index| ["--variables".to_owned(), format!("n{index}")])
        .collect::<Vec<_>>();
    let selected: Vec<_> = selectors.iter().map(String::as_str).collect();
    for flags in [vec![], selected.clone()] {
        let output = compare(&result, &golden, &flags);
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["num_variables"], COUNT + 1);
        assert_eq!(report["num_differences"], 0);
    }
    std::fs::write(&golden, table(true, true)).unwrap();
    let mut selected_fast = selected;
    selected_fast.push("--fail-fast");
    for (flags, first) in [(vec!["--fail-fast"], "V(n17)"), (selected_fast, "V(n1498)")] {
        let output = compare(&result, &golden, &flags);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["num_differences"], 1);
        assert_eq!(report["differences"][0]["variable"], first);
    }
}

#[test]
fn qualified_names_do_not_select_a_different_signals_alias() {
    let dir = test_dir("qualified_alias_index");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(&result, "time,V(x),V(V(x))\n0,1,2\n").unwrap();
    std::fs::write(&golden, "time,V(x),V(V(x))\n0,1,9\n").unwrap();
    for flags in [
        vec!["--variables", "V(x)"],
        vec![
            "--variables",
            "x",
            "--variables",
            "V(x)",
            "--variables",
            "x",
        ],
    ] {
        let output = compare(&result, &golden, &flags);
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["num_variables"], 2);
    }
    assert_eq!(
        compare(&result, &golden, &["--variables", "V(V(x))"])
            .status
            .code(),
        Some(3)
    );
}

#[test]
fn selectors_keep_hdl_case_and_share_conversion_aliases() {
    let dir = test_dir("hdl_comparison_selection");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(&result, "time,D(clk),D(CLK),E(vref)\n0,1,0,2\n").unwrap();
    std::fs::write(&golden, "time,d(clk),D(CLK),E(vref)\n0,1,1,2\n").unwrap();
    for selector in ["clk", "D(clk)", "vref"] {
        let output = compare(&result, &golden, &["--variables", selector]);
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["num_signals"], 1);
        assert_eq!(report["coverage"]["matched"]["count"], 1);
        assert_eq!(report["coverage"]["excluded"]["count"], 2);
    }
    for selector in ["Clk", "D(Clk)", "CLK"] {
        let output = compare(
            &result,
            &golden,
            &["--variables", selector, "--ignore-missing"],
        );
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        if selector != "CLK" {
            assert!(String::from_utf8_lossy(&output.stdout).contains("ambiguous"));
        }
    }
    std::fs::write(&result, "time,D(clk)\n0,1\n").unwrap();
    std::fs::write(&golden, "time,D(CLK)\n0,1\n").unwrap();
    assert_eq!(compare(&result, &golden, &[]).status.code(), Some(3));
    assert!(
        compare(&result, &result, &["--variables", "clk"])
            .status
            .success()
    );
    for header in ["V(x),D(x)", "E(x),D(x)", "MAG(x),VDB(x)"] {
        std::fs::write(&result, format!("time,{header}\n0,1,1\n")).unwrap();
        let output = compare(&result, &result, &["--variables", "x"]);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("ambiguous"));
    }
}

#[test]
fn comparison_waivers_report_raw_issues_and_never_waive_numeric_failures() {
    let dir = test_dir("comparison_waivers");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(&golden, "time,V(out),V(ref)\n0,1,2\n1,2,3\n").unwrap();
    std::fs::write(&result, "time,V(out),I(new)\n0,1,0\n").unwrap();
    let both = &["--ignore-missing", "--allow-truncated"][..];
    for (args, count, accepted) in [
        (&[][..], 0, false),
        (&["--ignore-missing"][..], 1, false),
        (&["--allow-truncated"][..], 1, false),
        (both, 2, true),
    ] {
        let output = compare(&result, &golden, args);
        assert_eq!(
            output.status.code(),
            Some(if accepted { 0 } else { 3 }),
            "{output:?}"
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["raw_passed"], false);
        assert_eq!(report["accepted"], accepted);
        assert_eq!(report["waived_count"], count);
        let coverage = &report["coverage"];
        assert_eq!(coverage["matched"]["names"][0], "V(out)");
        assert_eq!(coverage["missing_from_result"]["names"][0], "V(ref)");
        assert_eq!(coverage["excluded"]["names"][0], "I(new)");
        assert_eq!(coverage["result_range"], serde_json::json!([0.0, 0.0]));
        assert_eq!(coverage["golden_range"], serde_json::json!([0.0, 1.0]));
    }
    for candidate in ["time,V(out)\n0,9\n", "time,I(new)\n0,1\n"] {
        std::fs::write(&result, candidate).unwrap();
        let output = compare(&result, &golden, both);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["accepted"], false);
        assert_eq!(report["raw_passed"], false);
    }
}
