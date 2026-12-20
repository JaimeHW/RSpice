//! Isolated job reuse needs the same inputs and intact, completed evidence.
mod common;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn invoke(root: &Path, dir: &str, workers: &str, retry: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rspice"));
    cmd.current_dir(root)
        .env("RSPICE_MAX_BATCH_RUNS", "0")
        .args([
            "--quiet",
            "--error-format",
            "json",
            "campaign",
            "src/suite.toml",
            "-o",
            dir,
            "-j",
            workers,
        ]);
    if let Some(retry) = retry {
        cmd.args(["--retry", &format!("{retry}/campaign.json")]);
    }
    cmd.output().unwrap()
}

fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn suite(root: &Path, text: &str) {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/suite.toml"),
        format!("schema_version=1\n{text}"),
    )
    .unwrap();
}

fn results(root: &Path, name: &str) -> Value {
    let result = json(&root.join(name).join("campaign.json"));
    assert_eq!(result["schema"], "rspice.campaign");
    assert_eq!(result["schema_version"], 1);
    let xml = fs::read_to_string(root.join(name).join("junit.xml")).unwrap();
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let cases: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("testcase"))
        .collect();
    let jobs = result["jobs"].as_array().unwrap();
    assert_eq!(cases.len(), jobs.len());
    for (case, job) in cases.iter().zip(jobs) {
        assert_eq!(case.attribute("name"), job["id"].as_str());
        assert_eq!(
            case.children().any(|n| n.has_tag_name("failure")),
            job["status"] == "failed"
        );
    }
    result
}

const DECK: &str = "Rail\n.include supply.inc\nR1 out 0 1k\n.op\n.meas op peak MAX V(out)\n.assert rail expr='V(out)' max=2 level=error\n.end\n";

#[test]
fn retry_is_manifest_ordered_and_keeps_original_provenance() {
    let dir = common::test_dir("campaign-retry");
    suite(
        &dir,
        "[[jobs]]\nid='left'\ndeck='rail.cir'\ndefines=['vdd=1']\n[[jobs]]\nid='right'\ndeck='rail.cir'\ndefines=['vdd=3']\n[[jobs]]\nid='missing'\ndeck='late.cir'\n",
    );
    fs::write(dir.join("src/rail.cir"), DECK).unwrap();
    fs::write(dir.join("src/supply.inc"), "V1 out 0 {vdd}\n").unwrap();
    fs::write(dir.join(".rspicerc"), "invalid project config").unwrap();
    let output = invoke(&dir, "first", "2", None);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let first = results(&dir, "first");
    assert_eq!(first["workers"], 2);
    assert_eq!(first["counts"]["failed"], 2);
    for (i, id, code) in [(0, "left", 0), (1, "right", 3), (2, "missing", 66)] {
        assert_eq!(first["jobs"][i]["id"], id);
        assert_eq!(first["jobs"][i]["exit_code"], code, "{first}");
    }
    fs::write(
        dir.join("src/late.cir"),
        "late\nV1 out 0 5\nR1 out 0 1k\n.tran 1n 2n\n.end\n",
    )
    .unwrap();
    let original = fs::read_to_string(dir.join("src/suite.toml")).unwrap();
    fs::write(
        dir.join("src/suite.toml"),
        original.replace("vdd=3", "vdd=2"),
    )
    .unwrap();
    let output = invoke(&dir, "retry", "1", Some("first"));
    assert!(output.status.success(), "{output:?}");
    let retry = results(&dir, "retry");
    assert_eq!(retry["counts"]["reused"], 1, "{retry}");
    assert_eq!(retry["jobs"][0]["evidence"], first["jobs"][0]["evidence"]);
    assert!(!dir.join("retry/left/result.json").exists());
    assert_eq!(
        json(&dir.join("retry/right/summary.json"))["job_id"],
        "right"
    );
    fs::write(dir.join("src/supply.inc"), "V1 out 0 {vdd*0.5}\n").unwrap();
    let output = invoke(&dir, "changed", "2", Some("retry"));
    assert!(output.status.success(), "{output:?}");
    let changed = results(&dir, "changed");
    assert_eq!(changed["counts"]["reused"], 1);
    assert_eq!(changed["jobs"][2]["status"], "reused");
    assert_eq!(changed["jobs"][0]["status"], "passed");
    assert_ne!(
        changed["jobs"][0]["evidence"]["plan_digest"],
        first["jobs"][0]["evidence"]["plan_digest"]
    );
}

#[test]
fn retry_refuses_missing_jobs_and_stale_or_missing_files() {
    let dir = common::test_dir("campaign-stale");
    suite(&dir, "[[jobs]]\nid='ok'\ndeck='ok.cir'\n");
    fs::write(
        dir.join("src/ok.cir"),
        "ok\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n",
    )
    .unwrap();
    let output = invoke(&dir, "first", "1", None);
    assert!(output.status.success(), "{output:?}");
    for (step, name) in ["result.json", "summary.json"].iter().enumerate() {
        let path = dir.join("first/ok").join(name);
        let original = fs::read(&path).unwrap();
        for index in 0..2 {
            if index == 0 {
                fs::write(&path, "bad").unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
            let attempt = format!("attempt{step}{index}");
            let output = invoke(&dir, &attempt, "1", Some("first"));
            assert!(!output.status.success(), "{output:?}");
            let result = results(&dir, &attempt);
            assert_eq!(result["accepted"], false);
            assert_eq!(result["jobs"][0]["status"], "failed");
            assert!(!dir.join(&attempt).join("ok/result.json").exists());
        }
        fs::write(&path, &original).unwrap();
    }
    let mut manifest = results(&dir, "first");
    manifest["jobs"] = serde_json::json!([]);
    fs::write(dir.join("first/campaign.json"), manifest.to_string()).unwrap();
    assert_eq!(
        invoke(&dir, "invalid", "1", Some("first")).status.code(),
        Some(65)
    );
    assert!(!dir.join("invalid").exists());
}

#[test]
fn duplicate_and_nonportable_directories_are_refused_before_any_work() {
    let dir = common::test_dir("campaign-validation");
    for id in [
        "",
        "TT",
        "../escape",
        "lPt1",
        "con",
        "file:alt",
        "name.",
        "a/b",
        "aux",
    ] {
        suite(
            &dir,
            &format!("[[jobs]]\nid='tt'\ndeck='ok.cir'\n[[jobs]]\nid='{id}'\ndeck='other.cir'\n"),
        );
        let output = invoke(&dir, "out", "1", None);
        assert_eq!(output.status.code(), Some(65), "{id}: {output:?}");
        assert!(!dir.join("out").exists());
    }
}

#[test]
fn seeded_mc_and_sweeps_survive_worker_changes_and_repeated_retry() {
    let dir = common::test_dir("campaign-seed");
    suite(
        &dir,
        "[[jobs]]\nid='mc'\ndeck='sample.cir'\nseed=7\n[[jobs]]\nid='sweep'\ndeck='sweep.cir'\n",
    );
    fs::write(dir.join("src/sample.cir"),"mc\n.param r=1k\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.mc 4 uniform .15 SEED 11 PARAMS r\n.end\n").unwrap();
    fs::write(
        dir.join("src/sweep.cir"),
        "step\n.param p=1\nV1 out 0 {p}\nR1 out 0 1k\n.step param p list 1 2\n.op\n.end\n",
    )
    .unwrap();
    for (attempt, workers, prior, expected) in [
        ("a", "1", None, 0),
        ("b", "2", Some("a"), 2),
        ("c", "2", Some("b"), 1),
    ] {
        if attempt == "c" {
            let path = dir.join("src/suite.toml");
            fs::write(
                &path,
                fs::read_to_string(&path)
                    .unwrap()
                    .replace("seed=7", "seed=8"),
            )
            .unwrap();
        }
        let output = invoke(&dir, attempt, workers, prior);
        let result = results(&dir, attempt);
        assert!(output.status.success(), "{result} {output:?}");
        assert_eq!(result["counts"]["reused"], expected, "{result}");
    }
}

#[test]
fn each_deck_fails_independently_without_writing_to_its_source_directory() {
    let dir = common::test_dir("campaign-refuse");
    suite(
        &dir,
        "[[jobs]]\nid='write'\ndeck='write.cir'\n[[jobs]]\nid='control'\ndeck='control.cir'\n[[jobs]]\nid='safe'\ndeck='safe.cir'\n[[jobs]]\nid='hdl'\ndeck='hdl.cir'\n",
    );
    for (name, extra) in [
        ("write", ".savebias output.inc"),
        ("control", ".control\nop\n.endc"),
        ("safe", ".op"),
        ("hdl", ".va \"talker.va\" talker\n.tran 1n 2n"),
    ] {
        fs::write(
            dir.join(format!("src/{name}.cir")),
            format!("source\nV1 out 0 1\nR1 out 0 1k\n{extra}\n.end\n"),
        )
        .unwrap();
    }
    fs::write(
        dir.join("src/talker.va"),
        "module talker(); initial $fatal(1, \"not run\"); endmodule",
    )
    .unwrap();
    let output = invoke(&dir, "result", "2", None);
    let receipt = results(&dir, "result");
    assert_eq!(output.status.code(), Some(69), "{receipt} {output:?}");
    assert_eq!(receipt["counts"]["failed"], 3);
    assert_eq!(receipt["jobs"][3]["exit_code"], 69);
    assert_eq!(receipt["jobs"][2]["status"], "passed");
    assert!(!dir.join("src/output.inc").exists());
    assert_eq!(invoke(&dir, "result", "1", None).status.code(), Some(2));
    assert_eq!(results(&dir, "result"), receipt);
}

#[test]
fn changed_config_and_constrained_workers_are_checked_on_retry() {
    let dir = common::test_dir("campaign-config");
    suite(
        &dir,
        "[[jobs]]\nid='a'\ndeck='ok.cir'\n[[jobs]]\nid='b'\ndeck='ok.cir'\n",
    );
    fs::write(
        dir.join("src/ok.cir"),
        "ok\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n",
    )
    .unwrap();
    let run = |name: &str, workers: &str, retry: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rspice"));
        cmd.current_dir(&dir).args([
            "--config",
            "limits.toml",
            "campaign",
            "src/suite.toml",
            "-o",
            name,
            "-j",
            workers,
        ]);
        if retry {
            cmd.args(["--retry", "base/campaign.json"]);
        }
        cmd.output().unwrap()
    };
    fs::write(
        dir.join("limits.toml"),
        "[resources]\nmax_parallel_workers=1\n",
    )
    .unwrap();
    assert!(run("base", "1", false).status.success());
    assert_eq!(run("denied", "2", true).status.code(), Some(75));
    assert!(!dir.join("denied").exists());
    fs::write(dir.join("limits.toml"), "[simulation]\ntemperature=42.0\n").unwrap();
    let out = run("revision", "1", true);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(results(&dir, "revision")["counts"]["reused"], 0);
}
