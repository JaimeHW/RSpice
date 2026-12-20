//! Preparation and execution use one plan and one set of source protections.
mod common;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::{Command, Output};

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args(["--isolated", "--error-format", "json", "--quiet"])
        .env("RSPICE_USER_TOKEN", "unrelated-secret")
        .args(args)
        .output()
        .unwrap()
}
fn json(output: &Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!value.to_string().contains("unrelated-secret"));
    value
}
#[test]
fn dry_run_reserves_destinations_without_artifacts_or_recovery() {
    let dir = common::test_dir("plan-reserve");
    let deck = "test\n.include model.inc\nR1 out 0 1k\n.op\n.end\n";
    std::fs::write(dir.join("amp.cir"), deck).unwrap();
    let model = "V1 out 0 1\n";
    std::fs::write(dir.join("model.inc"), model).unwrap();
    std::fs::write(dir.join("ci.toml"), "[output]\noutput_directory='sim'\n").unwrap();
    std::fs::write(dir.join("run.xml"), "existing").unwrap();
    let args = [
        "--config",
        "ci.toml",
        "run",
        "amp.cir",
        "--dry-run",
        "-o",
        "raw.csv",
        "-f",
        "csv",
        "--summary",
        "plan.json",
        "--timings",
        "time.json",
        "--report-file",
        "run.xml",
        "--report-format",
        "junit",
        "--meas-file",
        "values.json",
    ];
    let output = run(&dir, &args);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    let plan: Value =
        serde_json::from_slice(&std::fs::read(dir.join("plan.json")).unwrap()).unwrap();
    assert_eq!(plan["schema"], "rspice.run.plan");
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["expected_checks"]["total"], 0);
    assert!(
        plan["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["path"].as_str().unwrap().ends_with("raw.csv"))
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("run.xml")).unwrap(),
        "existing"
    );
    for item in ["sim", "time.json", "values.json"] {
        assert!(!dir.join(item).exists());
    }
    for flag in [
        "--summary",
        "--timings",
        "--report-file",
        "--meas-file",
        "-o",
    ] {
        let output = run(&dir, &["run", "amp.cir", "--dry-run", flag, "model.inc"]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("model.inc")).unwrap(),
            model
        );
    }
    assert_eq!(
        run(
            &dir,
            &["run", "amp.cir", "--dry-run", "--summary", "sim/no.json"]
        )
        .status
        .code(),
        Some(73)
    );
    assert!(!dir.join("sim").exists());
}

#[test]
fn plan_effective_values_and_digests_track_execution() {
    let dir = common::test_dir("plan-values");
    std::fs::write(dir.join("amp.cir"),"settings\n.param q=1\nV1 out 0 {q}\nR1 out 0 1k\n.temp 20 30\n.op\n.meas op v max V(out) goal=2\n.assert ok expr='V(out)' max=3 level=error\n.end\n").unwrap();
    let mut args = vec![
        "run",
        "amp.cir",
        "--summary",
        "-",
        "-D",
        "q=2",
        "-o",
        "wave.csv",
        "-f",
        "csv",
        "--timeout",
        "30",
        "--allow-nonfinite",
        "--dry-run",
    ];
    let plan = json(&run(&dir, &args));
    args.pop();
    let outcome = json(&run(&dir, &args));
    assert_ne!(plan["run_id"], outcome["run_id"]);
    assert_eq!(plan["plan_digest"], outcome["plan_digest"]);
    assert_eq!(plan["expected_checks"], outcome["expected_checks"]);
    assert_eq!(plan["expected_checks"]["total"], 4);
    assert_eq!(plan["expected_checks"]["measurement_targets"], 2);
    let provenance = &plan["reproducibility"];
    assert_eq!(provenance["waivers"]["allow_nonfinite"], true);
    assert_eq!(provenance["timeout_secs"], 30.);
    assert_eq!(provenance["overrides"]["parameters"][0], "q=2");
    for (i, temperature) in [20., 30.].into_iter().enumerate() {
        let run = &plan["runs"][i];
        let settings = &provenance["settings"][run["settings_id"].as_str().unwrap()];
        assert_eq!(settings["temperature_c"], temperature);
        assert_eq!(settings["temperature_source"], "axis");
        assert_eq!(run["coordinate"], outcome["runs"][i]["coordinate"]);
        assert_eq!(run["name"], outcome["runs"][i]["name"]);
        assert_eq!(
            run["analyses"][0]["id"],
            outcome["runs"][i]["analyses"][0]["id"]
        );
    }
    let hashes = outcome["artifact_digests"].as_array().unwrap();
    assert_eq!(hashes.len(), outcome["outputs"].as_array().unwrap().len());
    for artifact in hashes {
        let bytes = std::fs::read(dir.join(artifact["path"].as_str().unwrap())).unwrap();
        assert_eq!(artifact["sha256"], format!("{:x}", Sha256::digest(bytes)));
    }
}

#[test]
fn dry_run_stops_before_convergence_and_preserves_source_errors() {
    let dir = common::test_dir("plan-nosolve");
    std::fs::write(
        dir.join("amp.cir"),
        "singular\nV1 out 0 1\nV2 out 0 2\n.op\n.end\n",
    )
    .unwrap();
    let plan = json(&run(&dir, &["run", "amp.cir", "--dry-run"]));
    assert_eq!(plan["status"], "planned");
    assert!(!run(&dir, &["run", "amp.cir"]).status.success());
    std::fs::write(
        dir.join("amp.cir"),
        "unsupported\nV1 out 0 1\n.op\n.hbac\n.end\n",
    )
    .unwrap();
    for extra in [&["--dry-run"][..], &[][..]] {
        let mut args = vec!["run", "amp.cir", "--summary", "receipt.json"];
        args.extend_from_slice(extra);
        let output = run(&dir, &args);
        assert_eq!(output.status.code(), Some(69), "{output:?}");
        assert!(!dir.join("receipt.json").exists());
    }
}

#[test]
fn implicit_table_and_per_point_files_are_conditional_alternatives() {
    let dir = common::test_dir("plan-table");
    std::fs::write(
        dir.join("amp.cir"),
        "temp\nV1 out 0 1\nR1 out 0 1k\n.temp 20 30\n.end\n",
    )
    .unwrap();
    let doc = json(&run(
        &dir,
        &["run", "amp.cir", "-o", "wave.csv", "-f", "csv", "--dry-run"],
    ));
    let outputs = doc["outputs"].as_array().unwrap();
    assert!(outputs.iter().any(|entry| entry["path"] == "wave.csv"));
    assert!(
        outputs
            .iter()
            .filter(|entry| entry["role"] == "result")
            .all(|entry| entry["conditional"] == true)
    );
    assert_eq!(doc["runs"][0]["analyses"][0]["id"], "op-001");
}

#[test]
fn digest_uses_decoded_snapshots_and_respects_separate_external_file_budget() {
    let dir = common::test_dir("plan-sources");
    let deck = "test\n.include part.inc\nR1 out 0 1k\n.op\n.end\n";
    let part = "V1 out 0 1\n";
    for (file, text) in [("amp.cir", deck), ("part.inc", part)] {
        let bytes = "\u{feff}"
            .encode_utf16()
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        std::fs::write(dir.join(file), bytes).unwrap();
    }
    std::fs::write(
        dir.join("ci.toml"),
        "[resources]\nmax_external_data_bytes=1\n",
    )
    .unwrap();
    let doc = json(&run(
        &dir,
        &["--config", "ci.toml", "run", "amp.cir", "--dry-run"],
    ));
    let files = doc["reproducibility"]["dependencies"].as_array().unwrap();
    for (name, text) in [("amp.cir", deck), ("part.inc", part)] {
        let file = files.iter().find(|file| file["path"] == name).unwrap();
        assert_eq!(file["basis"], "text");
        assert_eq!(
            file["sha256"],
            format!("{:x}", Sha256::digest(text.as_bytes()))
        );
    }
}

#[test]
fn identical_project_roots_have_the_same_digest_for_a_subdirectory_deck() {
    let dir = common::test_dir("plan-relocate");
    let plan = |label: &str| {
        let root = dir.join(label);
        std::fs::create_dir_all(root.join("decks")).unwrap();
        std::fs::create_dir_all(root.join("folder")).unwrap();
        std::fs::write(root.join("ci.toml"), "[simulation]\nreltol=1e-4\n").unwrap();
        std::fs::write(root.join("folder/value.inc"), ".param gain=1\n").unwrap();
        std::fs::write(
            root.join("decks/amp.cir"),
            "bias\n.include value.inc\nV1 out 0 {gain}\nR1 out 0 1k\n.op\n.end\n",
        )
        .unwrap();
        json(&run(
            &root,
            &[
                "--config",
                "ci.toml",
                "run",
                "decks/amp.cir",
                "--dry-run",
                "-I",
                "folder",
                "-o",
                "out.csv",
                "-f",
                "csv",
            ],
        ))
    };
    let a = plan("one");
    let b = plan("two");
    assert_ne!(a["run_id"], b["run_id"]);
    assert_eq!(a["plan_digest"], b["plan_digest"]);
    assert_eq!(
        a["reproducibility"]["configuration"]["files"],
        serde_json::json!(["../ci.toml"])
    );
    assert!(
        a["reproducibility"]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["path"] == "../folder/value.inc")
    );
}

#[test]
fn coordinate_preflight_never_runs_hdl_initial_tasks() {
    let dir = common::test_dir("plan-hdl");
    let model = include_str!("fixtures/cli_release/talker.va").replace(
        "#(1:2:3) $display(\"t=%0t\", $time);",
        "$fatal(1, \"unexpected execution\");",
    );
    let circuit = include_str!("fixtures/cli_release/mixed.cir").replace(
        "rp p 0 1k",
        ".param k=1\n.step param k list 1 2\nrp p 0 {k*1000}",
    );
    std::fs::write(dir.join("talker.va"), model).unwrap();
    std::fs::write(dir.join("mixed.cir"), circuit).unwrap();
    let mut args = vec![
        "run",
        "mixed.cir",
        "--summary",
        "-",
        "-o",
        "wave.csv",
        "-f",
        "csv",
        "--dry-run",
    ];
    let plan = json(&run(&dir, &args));
    assert_eq!(plan["runs"].as_array().unwrap().len(), 2);
    assert!(
        !plan["reproducibility"]["dynamic_work"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    args.pop();
    let execution = run(&dir, &args);
    assert_eq!(execution.status.code(), Some(3), "{execution:?}");
    let result: Value = serde_json::from_slice(&execution.stdout).unwrap();
    assert_eq!(result["plan_digest"], plan["plan_digest"]);
    for point in result["runs"].as_array().unwrap() {
        assert_eq!(point["hdl_failures"], 1);
    }
}
