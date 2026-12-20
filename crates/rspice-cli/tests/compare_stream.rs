//! Selected readers must preserve complete-file validation and report offsets.
mod common;

use common::{compare, convert, test_dir};
use std::fmt::Write;

#[test]
fn a_single_probe_uses_absolute_indices_across_blocks_and_checks_the_tail() {
    let dir = test_dir("stream_blocks");
    let left = dir.join("result.csv");
    let right = dir.join("golden.csv");
    let mut golden = "time,V(out),V(other)\n".to_string();
    let mut result = golden.clone();
    for row in 0..16400 {
        let value = match row {
            8191 | 8192 => 2,
            16384.. => 11,
            _ => 1,
        };
        writeln!(golden, "{row},1,7").unwrap();
        writeln!(result, "{row},{value},12").unwrap();
    }
    std::fs::write(&left, result).unwrap();
    std::fs::write(&right, golden).unwrap();
    for format in ["csv", "tsv", "raw"] {
        let a = dir.join(format!("a.{format}"));
        let b = dir.join(format!("b.{format}"));
        convert(&left, &a, format);
        convert(&right, &b, format);
        for reference in [&b, &right] {
            let out = compare(&a, reference, &["--variables", "out"]);
            assert_eq!(out.status.code(), Some(3), "{out:?}");
            let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(doc["num_points"], 16400);
            assert_eq!(doc["num_signals"], 1);
            assert_eq!(doc["num_differences"], 18);
            assert_eq!(doc["differences"].as_array().unwrap().len(), 10);
            assert_eq!(doc["differences"][0]["index"], 8191);
            assert_eq!(doc["differences"][1]["index"], 8192);
            assert_eq!(doc["differences"][2]["index"], 16384);
            assert_eq!(doc["max_abs_diff"], 10.0);
            assert_eq!(doc["coverage"]["result_range"][1], 16399.0);
            assert_eq!(doc["coverage"]["excluded"]["names"][0], "V(other)");
            if format == "raw" {
                let detail = &doc["sections"]["details"][0];
                assert_eq!(detail["num_points"], 16400);
                assert_eq!(detail["comparison_passed"], false);
            }
        }
        let mut bad = std::fs::read(&a).unwrap();
        if format == "raw" {
            let n = bad.len();
            bad[n - 8..].copy_from_slice(&f64::NAN.to_le_bytes());
        } else {
            let sep = if format == "csv" { b',' } else { b'\t' };
            let row = bad.split_mut(|&c| c == b'\n').nth(16400).unwrap();
            let unselected = row.rsplit_mut(|&c| c == sep).next().unwrap();
            unselected[0] = b'x';
        }
        std::fs::write(&a, bad).unwrap();
        for flags in [
            &["--variables", "out"][..],
            &["--variables", "out", "--fail-fast"][..],
        ] {
            let refused = compare(&a, &b, flags);
            assert!(!refused.status.success(), "{refused:?}");
            assert!(
                refused.stdout.is_empty(),
                "bad input must fail before a comparison verdict: {refused:?}"
            );
        }
    }
}

#[test]
fn projected_interpolation_retains_arbitrary_target_order_and_held_logic() {
    let dir = test_dir("stream_order");
    let result = dir.join("result.csv");
    let golden = dir.join("golden.csv");
    std::fs::write(
        &result,
        "time,V(a),V(b),D(clk)\n0,0,6,0\n1,2,7,1\n2,4,8,0\n",
    )
    .unwrap();
    std::fs::write(
        &golden,
        "time,V(a),V(b),D(clk)\n2,4,0,0\n0.5,1,0,0\n1.5,3,0,1\n1,2,0,1\n",
    )
    .unwrap();
    for format in ["tsv", "raw"] {
        let a = dir.join(format!("a.{format}"));
        convert(&result, &a, format);
        let out = compare(
            &a,
            &golden,
            &["--interpolate", "--variables", "a", "--variables", "D(clk)"],
        );
        assert!(out.status.success(), "{out:?}");
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["num_signals"], 2);
        assert_eq!(doc["num_points"], 4);
    }
}
