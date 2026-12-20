mod common;

use common::test_dir;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

const BASE: &str = "* sample\nV1 a 0 1\nR1 a 0 1k\n";

fn invoke(dir: &Path, args: &[&str], code: i32) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?} {output:?}");
    output
}

#[test]
fn no_sibling_publishes_when_a_requested_analysis_is_unavailable() {
    for (cards, flags) in [
        (".hbac", &[][..]),
        (".op\n.op\n.hbac", &[]),
        (".step param p list 1 2\n.hbac", &[]),
        (".op\n.hbac", &["--corners", "tt,ss", "-j", "2"]),
        (".op\n.alter hot\n.hbac", &["-j", "2"]),
        (".op\n.hbac\n.control\nrun\n.endc", &[]),
    ] {
        let dir = test_dir("unavailable_analysis");
        std::fs::write(dir.join("deck.cir"), format!("{BASE}{cards}\n.end\n")).unwrap();
        let mut args = vec![
            "--error-format",
            "json",
            "run",
            "deck.cir",
            "-o",
            "result.csv",
            "-f",
            "csv",
            "--summary",
            "-",
        ];
        args.extend_from_slice(flags);
        let output = invoke(&dir, &args, 69);
        assert!(String::from_utf8_lossy(&output.stderr).contains("analysis.unrun_card"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{cards}");
    }
}

#[test]
fn check_and_run_reject_empty_and_misrouted_decks_but_allow_real_titles_and_noops() {
    let dir = test_dir("preflight_source");
    for (name, source) in [
        ("empty.cir", "title only\n* comment\n.end\n"),
        (
            "comments.cir",
            "title\n; note\n$ note\n# note\n// note\n.end ; done\n",
        ),
        ("end.cir", "title\n.end // no circuit\nV1 a 0 1\n"),
        ("end2.cir", "title\n.end $ done\n"),
        (
            "design.va",
            "/* note */ module tb; endmodule /* note\n */\n// done",
        ),
        ("design.v", "module tb; endmodule\n"),
        ("design.cir", "module tb; endmodule\n"),
        (
            "design.sp",
            "// test\n`timescale 1ns/1ps\nmodule tb;\nendmodule // tb\n",
        ),
        (
            "control.cir",
            "* broken\nV1 a 0 1\n.control\nif 0\nop\n.endc\n.end\n",
        ),
    ] {
        std::fs::write(dir.join(name), source).unwrap();
        for extra in [&[][..], &["--strict"]] {
            let mut check = vec!["check", name, "--json"];
            check.extend_from_slice(extra);
            let output = invoke(&dir, &check, 65);
            let document: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(document["strict_valid"], false);
            assert!(!document["errors"].as_array().unwrap().is_empty());
        }
        let run = invoke(&dir, &["run", name, "-o", "out.raw"], 65);
        if name.starts_with("design") {
            assert!(String::from_utf8_lossy(&run.stderr).contains(".hdl"));
        }
        assert!(!dir.join("out.raw").exists());
    }
    for cards in ["", ".control\nif 0\nop\nend\n.endc", ".op\n.plot op V(a)"] {
        std::fs::write(
            dir.join("valid.v"),
            format!("module tb; endmodule\nV1 a 0 1\nR1 a 0 1k\n{cards}\n.end\n"),
        )
        .unwrap();
        invoke(&dir, &["run", "valid.v"], 0);
        invoke(&dir, &["check", "valid.v", "--json"], 0);
    }
}

#[test]
fn explicit_connect_rule_resolves_implicit_boundary_warnings() {
    let dir = test_dir("boundary_supply");
    std::fs::write(
        dir.join("clock.v"),
        include_str!("fixtures/cli_release/clock.v"),
    )
    .unwrap();
    for explicit in [false, true] {
        let source = include_str!("fixtures/cli_release/clock.cir");
        let rule = if explicit {
            ".connectrules custom\n+ connect d2a #(.vsup(1.8));\nX1"
        } else {
            "X1"
        };
        std::fs::write(dir.join("clock.cir"), source.replace("X1", rule)).unwrap();
        for (args, status) in [
            (&["check", "clock.cir", "--json"][..], 0),
            (
                &["check", "clock.cir", "--json", "--strict", "--converters"],
                if explicit { 0 } else { 2 },
            ),
            (&["run", "clock.cir", "--summary", "-"], 0),
        ] {
            let mut command = vec!["--error-format", "json"];
            command.extend_from_slice(args);
            let output = invoke(&dir, &command, status);
            let document: Value = serde_json::from_slice(&output.stdout).unwrap();
            let warnings = document["warnings"].as_array().unwrap();
            let records = std::str::from_utf8(&output.stderr)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>();
            for record in &records {
                assert_eq!(record["run_id"], document["run_id"]);
                assert_eq!(record["tool"], document["tool"]);
                assert!(record["schema_version"].is_u64());
            }
            if explicit {
                assert!(warnings.is_empty(), "{warnings:?}");
                if args[0] == "run" {
                    assert_eq!(document["counts"]["warnings"], 0);
                    assert!(records.is_empty(), "{records:?}");
                }
            } else {
                for code in ["DEFAULT_BOUNDARY_SUPPLY", "DEFAULT_CONVERTER"] {
                    if args[0] == "run" {
                        assert_eq!(
                            records
                                .iter()
                                .filter(|r| r["diagnostic"]["code"] == code)
                                .count(),
                            1
                        );
                    }
                    assert!(
                        warnings.iter().any(|w| w["code"] == code
                            && w["message"].as_str().unwrap().contains("3.3 V")),
                        "{warnings:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn sar8_default_rails_and_inherited_timescale_survive_quiet_mode() {
    let dir = test_dir("sar8_warnings");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/mixed-corpus/c04-sar8/deck/ports.tran.cir");
    let deck = source.to_str().unwrap();
    for (args, code) in [
        (vec!["check", deck, "--json"], 0),
        (vec!["check", deck, "--json", "--strict"], 2),
        // Stop before the first conversion. Even a failed measurement
        // must retain the assumptions that went into this simulation.
        (vec!["run", deck, "--summary", "-", "--tran-stop", "2n"], 3),
    ] {
        let mut command = vec!["--quiet", "--error-format", "json"];
        command.extend_from_slice(&args);
        let output = invoke(&dir, &command, code);
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        let warnings = document["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        for (code, text) in [
            ("DEFAULT_CONVERTER", "900 mV"),
            ("DEFAULT_CONVERTER", "0 to 1.8 V"),
            ("VA-UNIT-TIMESCALE-INHERITED", "1ns/1ps"),
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|w| w["code"] == code && w["message"].as_str().unwrap().contains(text)),
                "{warnings:?}"
            );
        }
        if args[0] == "run" {
            assert_eq!(document["counts"]["warnings"], 3);
            let records = std::str::from_utf8(&output.stderr)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|record| record["schema"] == "rspice.diagnostic")
                .count();
            assert_eq!(records, 3);
        }
    }
}

#[test]
fn nominal_repeats_warn_once_in_human_and_machine_output() {
    let dir = test_dir("nominal_corners");
    std::fs::write(dir.join("deck.cir"), format!("{BASE}.op\n.end\n")).unwrap();
    std::fs::write(
        dir.join("models.lib"),
        "* corners\n.lib tt\n.param q=1\n.endl\n.lib ss\n.param q=2\n.endl\n",
    )
    .unwrap();
    let plain = invoke(&dir, &["run", "deck.cir", "--corners", "tt,ss"], 0);
    assert!(String::from_utf8_lossy(&plain.stderr).contains("nominal"));
    for library in [false, true] {
        let mut args = vec![
            "--error-format",
            "json",
            "--quiet",
            "run",
            "deck.cir",
            "--summary",
            "-",
            "--corners",
            "tt,ss",
            "-j",
            "2",
        ];
        if library {
            args.extend(["--corner-lib", "models.lib"]);
        }
        let output = invoke(&dir, &args, 0);
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            summary["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|w| w["code"] == "NOMINAL_CORNERS")
                .count(),
            usize::from(!library)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr)
                .matches("NOMINAL_CORNERS")
                .count(),
            usize::from(!library)
        );
    }
}
