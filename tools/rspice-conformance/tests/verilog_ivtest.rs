//! The ivtest selection against `tests/verilog/ivtest-manifest.tsv`.
//!
//! Nightly only (`.github/workflows/nightly-qualification.yml`, job `ivtest`), where the
//! workflow builds Icarus Verilog v13_0 from the pinned commit and points
//! `RSPICE_IVTEST_DIR` at that checkout's `ivtest` directory. Without the
//! variable the test reports the oracle absent and returns, unless
//! `RSPICE_VERILOG_ORACLES_REQUIRED=1` makes absence a failure.
//!
//! Every selected test runs through `rspice-ivtest`, concurrently, and any
//! outcome that regressed, or improved without being re-recorded, fails the
//! test. `RSPICE_IVTEST_JOBS=N` overrides the default job count.

use std::process::Command;
use std::time::Instant;

use rspice_conformance::suites::verilog::ivtest::ivtest_dir;
use rspice_conformance::suites::verilog::oracle::{ORACLES_REQUIRED_ENV, oracles_required};

#[test]
fn explicit_sv_checks_require_a_live_checkout() {
    let output = Command::new(env!("CARGO_BIN_EXE_rspice-ivtest"))
        .args(["run", "--sv"])
        .env_remove("RSPICE_IVTEST_DIR")
        .env_remove(ORACLES_REQUIRED_ENV)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("RSPICE_IVTEST_DIR is not set"));
}

#[test]
fn pinned_vcd_comparisons_measure_elapsed_time_including_a_quiet_tail() {
    use rspice_conformance::suites::verilog::ivtest::judge::{
        Expectation, ProducedFile, RunEnd, Verdict, judge,
    };
    use rspice_conformance::suites::verilog::ivtest::select::Class;
    let Ok(root) = ivtest_dir() else { return };
    for name in ["br_gh156.vcd.gold", "dump_memword.vcd", "vcd-dup.vcd.gold"] {
        let gold = std::fs::read_to_string(root.join("gold").join(name)).unwrap();
        let compare = |expected: &str, output: &str| {
            let diff = Expectation::Diff {
                produced: "test.vcd".into(),
                gold: expected.into(),
                skip: 2,
            };
            let end = RunEnd::Completed {
                end: "finish".into(),
                stdout: String::new(),
                files: vec![ProducedFile {
                    path: "test.vcd".into(),
                    text: output.into(),
                }],
            };
            matches!(judge(Class::Gold, &diff, &end), Verdict::Pass(_))
        };
        let check = |other: &str, matches: bool| {
            assert_eq!(compare(&gold, other), matches, "{name}");
            assert_eq!(compare(other, &gold), matches, "{name}");
        };
        check(&gold, true);
        let ps = gold.replace("1s", "1ps");
        check(&ps, false);
        let mut rescaled = String::new();
        for line in ps.lines() {
            if let Some(tick) = line.strip_prefix('#') {
                rescaled.push_str(&format!(
                    "#{}",
                    tick.parse::<u64>().unwrap() * 1_000_000_000_000
                ));
            } else {
                rescaled.push_str(line);
            }
            rescaled.push('\n');
        }
        check(&rescaled, true);
        check(&format!("{gold}\n#99\n"), false);
    }
}

#[test]
fn pinned_sv_selection_keeps_the_original_editions_and_all_exclusions_visible() {
    use rspice_conformance::suites::verilog::ivtest::select::{self, Class};
    let Ok(root) = ivtest_dir() else { return };
    let candidates = select::sv_candidates(&root).expect("v13_0 selection");
    assert_eq!(candidates.len(), 206);
    let selected: Vec<_> = candidates.iter().filter(|c| c.selected()).collect();
    assert_eq!(selected.len(), 122);
    let mut groups = std::collections::BTreeMap::new();
    for candidate in &candidates {
        *groups.entry(select::sv_eligibility(candidate)).or_insert(0) += 1;
    }
    assert_eq!(
        groups,
        std::collections::BTreeMap::from([
            ("legacy-identifier", 42),
            ("legacy-bits", 22),
            ("macro-parameter", 1),
            ("specify-polarity", 3),
            ("implicit-syntax", 10),
            ("runtime-format", 3),
            ("include-path", 1),
            ("compiler-extension", 2),
            ("2009-only-rejection", 4),
            ("expected-rejection", 33),
            ("simulation", 85),
        ])
    );
    for (flag, count) in [("-g2005-sv", 66), ("-g2009", 45), ("-g2012", 11)] {
        assert_eq!(
            selected
                .iter()
                .filter(|c| select::sv_generation(&c.entry) == Some(flag))
                .count(),
            count
        );
    }
    assert_eq!(
        selected
            .iter()
            .filter(|c| c.class == Some(Class::CompileError))
            .count(),
        37
    );
    // An identifier, a specify path and a built-in used in extension mode.
    for name in ["andnot1", "pr1587634", "br_gh533"] {
        assert!(
            candidates
                .iter()
                .any(|c| c.entry.name == name && !c.selected())
        );
    }
    let excluded = Command::new(env!("CARGO_BIN_EXE_rspice-ivtest"))
        .args(["run", "--sv", "--only", "andnot1"])
        .output()
        .unwrap();
    assert_eq!(excluded.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&excluded.stderr).contains("andnot1 is excluded from SV"));
}

#[test]
fn every_ivtest_outcome_matches_the_manifest() {
    if let Err(absent) = ivtest_dir() {
        assert!(
            !oracles_required(),
            "{absent}; {ORACLES_REQUIRED_ENV} makes that a failure"
        );
        println!("{absent}");
        return;
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_rspice-ivtest"));
    command.arg("run");
    if let Ok(jobs) = std::env::var("RSPICE_IVTEST_JOBS") {
        command.arg("--jobs").arg(jobs);
    }
    let started = Instant::now();
    let output = command.output().expect("spawn rspice-ivtest");
    // The per-test lines, then the summary and any drift.
    println!("{}", String::from_utf8_lossy(&output.stderr));
    println!("{}", String::from_utf8_lossy(&output.stdout));
    println!("ivtest: {:.1} s wall", started.elapsed().as_secs_f64());
    assert!(
        output.status.success(),
        "ivtest drifted from the manifest ({}); the outcomes and the drift are printed above",
        output.status
    );
}
