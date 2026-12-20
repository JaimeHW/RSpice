//! A resumed DC population is the same set of indexed trials, not a new sample.
mod common;

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const SOURCE: &str =
    "MC continuation\n.include input.inc\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.end\n";

fn source(path: &Path) {
    fs::write(path.join("deck.cir"), SOURCE).unwrap();
    fs::write(path.join("input.inc"), ".param r=1k\n").unwrap();
}
fn invoke(path: &Path, args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(path)
        .args([
            "--isolated",
            "--error-format",
            "json",
            "--quiet",
            "run",
            "deck.cir",
        ])
        .args(args.split_ascii_whitespace())
        .output()
        .unwrap()
}
fn command(start: usize, len: usize, name: &str) -> String {
    format!(
        "--monte-carlo {len} --mc-start {start} --mc-param r --mc-distribution uniform --mc-spread 0.1 --seed 77 --save V(out) --mc-checkpoint {name}.bin -o {name}.json -f json --summary -"
    )
}
fn ok(path: &Path, flags: &str) -> Value {
    let out = invoke(path, flags);
    assert!(out.status.success(), "{flags} {out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
fn document(path: &Path, name: &str) -> Value {
    serde_json::from_slice(&fs::read(path.join(format!("{name}.json"))).unwrap()).unwrap()
}

#[test]
fn failed_trials_are_completed_and_never_shift_the_remaining_ids() {
    let dir = common::test_dir("mc-failures");
    // A sampled zero transconductance leaves the driven node without a DC path.
    fs::write(
        dir.join("deck.cir"),
        "MC failures\n.param r=1\nI1 0 out 1m\nG1 out 0 out 0 {if(r>1,0.001,0)}\n.end\n",
    )
    .unwrap();
    let run = ok(&dir, &command(0, 12, "trial"));
    let ids = &document(&dir, "trial")["payload"]["successfulTrialIndices"];
    assert_eq!(ids, &serde_json::json!([0, 2, 9]));
    assert_eq!(run["monte_carlo_progress"]["statistical_failures"], 9);
    let resumed = ok(
        &dir,
        &format!(
            "{} --mc-resume trial.bin --mc-merge-only",
            command(0, 12, "restored")
        ),
    );
    assert_eq!(resumed["monte_carlo_progress"]["restored"], 12);
    assert_eq!(resumed["monte_carlo_progress"]["new"], 0);
    assert_eq!(resumed["monte_carlo_progress"]["statistical_failures"], 9);
    assert_eq!(document(&dir, "trial"), document(&dir, "restored"));
}

#[test]
fn named_samples_match_an_authored_start_and_publication_errors_are_fatal() {
    let dir = common::test_dir("mc-authored");
    source(&dir);
    let batch = command(7, 12, "sampled");
    let output = invoke(&dir, &batch.replace("sampled.bin", "missing/fail.bin"));
    assert_eq!(output.status.code(), Some(73), "{output:?}");
    assert!(!dir.join("sampled.json").exists());
    ok(&dir, &batch);
    fs::write(
        dir.join("deck.cir"),
        SOURCE.replace(".end", ".mc 12 uniform 0.1 START 7 SEED 77 PARAMS r\n.end"),
    )
    .unwrap();
    ok(&dir, "--summary - -f json -o authored.json");
    let lhs = document(&dir, "sampled");
    let rhs = document(&dir, "authored");
    assert_eq!(
        lhs["payload"]["successfulTrialIndices"],
        rhs["payload"]["successfulTrialIndices"]
    );
    let voltage = |doc: &Value| {
        let mut stat = doc["payload"]["statistics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"].as_str().unwrap().eq_ignore_ascii_case("V(out)"))
            .unwrap()
            .clone();
        // Authored MC canonicalizes names, while --save preserves user spelling.
        stat["name"] = Value::from("V(out)");
        stat
    };
    assert_eq!(voltage(&lhs), voltage(&rhs));
}

#[test]
fn explicit_probes_replace_authored_output_selection_as_in_ordinary_runs() {
    let dir = common::test_dir("mc-selection");
    source(&dir);
    fs::write(
        dir.join("deck.cir"),
        SOURCE.replace(".end", ".print op V(in)\n.save V(in)\n.end"),
    )
    .unwrap();
    let summary = ok(&dir, &command(0, 4, "explicit"));
    assert_eq!(
        summary["reproducibility"]["monte_carlo_checkpoint"]["observations"],
        serde_json::json!(["V(out)"])
    );
    let result = document(&dir, "explicit");
    let stats = result["payload"]["statistics"].as_array().unwrap();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0]["name"], "V(out)");
}

#[test]
fn split_and_sparse_restart_match_one_shot_samples_statistics_and_exact_bytes() {
    let dir = common::test_dir("mc-split");
    source(&dir);
    let whole = ok(&dir, &command(7, 12, "whole"));
    let left = ok(&dir, &command(7, 4, "left"));
    let mid = ok(&dir, &command(11, 3, "middle"));
    let tail = ok(&dir, &command(14, 5, "tail"));
    let population = &whole["reproducibility"]["monte_carlo_checkpoint"];
    assert_eq!(population["seed"], 77);
    assert_eq!(population["first_trial"], 7);
    assert_eq!(population["observations"], serde_json::json!(["V(out)"]));
    assert!(population["population_id"].is_string());
    for receipt in [left, mid, tail] {
        assert_eq!(
            receipt["reproducibility"]["monte_carlo_checkpoint"]["population_id"],
            population["population_id"]
        );
    }
    let full = document(&dir, "whole");
    assert_eq!(
        full["payload"]["successfulTrialIndices"],
        serde_json::json!([7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18])
    );
    for (name, inputs, restored) in [
        (
            "merged",
            "--mc-merge-only --mc-resume tail.bin --mc-resume left.bin --mc-resume middle.bin",
            12,
        ),
        ("resumed", "--mc-resume tail.bin --mc-resume left.bin", 9),
    ] {
        let receipt = ok(&dir, &format!("{} {inputs}", command(7, 12, name)));
        assert_eq!(receipt["monte_carlo_progress"]["restored"], restored);
        assert_eq!(receipt["monte_carlo_progress"]["new"], 12 - restored);
        assert_eq!(receipt["monte_carlo_progress"]["pending"], 0);
        assert_eq!(document(&dir, name), full);
        assert_eq!(
            fs::read(dir.join(format!("{name}.bin"))).unwrap(),
            fs::read(dir.join("whole.bin")).unwrap()
        );
    }
    // A request with a single exact in-place renewal is supported.
    let renewal = format!("{} --mc-resume left.bin", command(7, 12, "left"));
    let receipt = ok(&dir, &renewal);
    assert_eq!(receipt["monte_carlo_progress"]["restored"], 4);
    assert_eq!(document(&dir, "left"), full);
}

#[test]
fn invalid_merges_never_renew_the_last_good_checkpoint() {
    let dir = common::test_dir("mc-invalid");
    source(&dir);
    ok(&dir, &command(0, 4, "prior"));
    ok(&dir, &command(3, 2, "overlap"));
    ok(&dir, &command(6, 2, "late"));
    let original = fs::read(dir.join("prior.bin")).unwrap();
    fs::write(dir.join("corrupt.bin"), &original[..original.len() - 1]).unwrap();
    let request = format!("{} --mc-resume prior.bin", command(0, 8, "prior"));
    for flags in [
        format!("{request} --mc-merge-only --mc-resume late.bin"),
        format!("{request} --mc-resume overlap.bin"),
        format!("{request} --mc-resume prior.bin"),
        format!("{request} --mc-resume corrupt.bin"),
        request.replace("--seed 77", "--seed 78"),
        request.replace("uniform", "gaussian"),
        request.replace("0.1", "0.2"),
        request.replace("V(out)", "V(in)"),
        request.replace("--mc-start 0", "--mc-start 2"),
        format!("{request} -D r=1234"),
    ] {
        let out = invoke(&dir, &flags);
        assert_eq!(out.status.code(), Some(65), "{flags} {out:?}");
        assert_eq!(fs::read(dir.join("prior.bin")).unwrap(), original);
    }
    // A changed dependency with identical nominal values still invalidates reuse.
    fs::write(dir.join("input.inc"), ".param r=1000\n").unwrap();
    let out = invoke(&dir, &request);
    assert_eq!(out.status.code(), Some(65), "{out:?}");
    assert_eq!(fs::read(dir.join("prior.bin")).unwrap(), original);
}

#[test]
fn preflight_validates_the_population_and_protects_sources() {
    let dir = common::test_dir("mc-prepare");
    source(&dir);
    let flags = command(0, 4, "planned");
    let plan = ok(&dir, &format!("{flags} --dry-run"));
    assert_eq!(plan["schema"], "rspice.run.plan");
    assert!(!dir.join("planned.bin").exists());
    assert!(!dir.join("planned.json").exists());
    let actual = ok(&dir, &flags);
    assert_eq!(plan["plan_digest"], actual["plan_digest"]);
    let bytes = fs::read(dir.join("planned.bin")).unwrap();
    for alias in ["deck.cir", "input.inc", "planned.json"] {
        let prior = fs::read(dir.join(alias)).unwrap();
        let out = invoke(&dir, &flags.replace("planned.bin", alias));
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert_eq!(fs::read(dir.join(alias)).unwrap(), prior);
    }
    let out = invoke(
        &dir,
        &format!(
            "{} --mc-resume planned.bin",
            command(0, 4, "report").replace("--summary -", "--summary planned.bin")
        ),
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(fs::read(dir.join("planned.bin")).unwrap(), bytes);
}

#[test]
fn unsupported_checks_and_excessive_ranges_are_rejected_before_trial_one() {
    let dir = common::test_dir("mc-checks");
    source(&dir);
    let flags = command(0, 4, "untouched");
    for card in [
        ".assert rail expr='V(out)' max=0.1 level=error",
        ".meas op x MAX V(out)",
        ".tran 1n 5n",
        ".step param r list 500 1000",
    ] {
        fs::write(
            dir.join("deck.cir"),
            SOURCE.replace(".end", &format!("{card}\n.end")),
        )
        .unwrap();
        let out = invoke(&dir, &flags);
        assert_eq!(out.status.code(), Some(69), "{card} {out:?}");
        assert!(!dir.join("untouched.bin").exists());
    }
    source(&dir);
    let out = invoke(&dir, &command(usize::MAX, 1, "untouched"));
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let out = invoke(&dir, &command(usize::MAX - 10, 1, "untouched"));
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(!dir.join("untouched.bin").exists());
}
