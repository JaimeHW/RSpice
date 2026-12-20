//! Typed study points retain ordinary evidence and match authored circuit controls.
mod common;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const CIRCUIT: &str =
    "Axis study\n.include params.inc\nV1 in 0 DC 1 AC 1\nR1 in out {q}\nR2 out 0 {load}\n.end\n";
fn fixture(root: &Path, axis: Value) -> Value {
    fs::create_dir(root.join("circuits")).unwrap();
    fs::write(root.join("config.toml"), "").unwrap();
    fs::write(root.join("circuits/main.cir"), CIRCUIT).unwrap();
    fs::write(
        root.join("circuits/params.inc"),
        ".param r=1k q=2*r load=1k\n",
    )
    .unwrap();
    let doc = json!({
        "schema_version":3,"id":"54dac9d3-e7c4-46d3-b2ae-9db058426b19","axis":axis,
        "circuit":{"path":"circuits/main.cir"},"tasks":[{"id":"bias","analysis":"DcOp"}]
    });
    save(root, &doc);
    doc
}
fn save(root: &Path, doc: &Value) {
    fs::write(root.join("study.json"), serde_json::to_vec(doc).unwrap()).unwrap();
}
fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rspice"));
    cmd.current_dir(root).args([
        "--isolated",
        "--config",
        "config.toml",
        "--quiet",
        "--error-format",
        "json",
    ]);
    cmd
}
fn run(root: &Path, mode: &str) -> Output {
    let mut cmd = command(root);
    cmd.args(["study", mode, "study.json", "--json"]);
    if mode == "run" {
        cmd.args(["-o", "out.json", "--progress-json"]);
    }
    cmd.output().unwrap()
}
fn verify(output: &Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}
fn point(root: &Path, item: &Value) -> Value {
    let file = root.join(item["path"].as_str().unwrap());
    let bytes = fs::read(&file).unwrap();
    assert_eq!(item["sha256"], format!("{:x}", Sha256::digest(&bytes)));
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(data["schema"], "rspice.study.results");
    assert_eq!(data["schema_version"], 1);
    assert_eq!(data["task_outcomes"], item["task_outcomes"]);
    assert_eq!(data["success"], item["success"]);
    assert_eq!(data["preparation"]["coordinate"], item["coordinate"]);
    assert_eq!(
        data["preparation"]["snapshot_digest"],
        item["snapshot_digest"]
    );
    assert!(data["study"].get("axis").is_none());
    let retained: rspice_formats::project_results::ProjectSimulationResults =
        serde_json::from_value(data["results"].clone()).unwrap();
    retained.validate().unwrap();
    let restored = retained
        .restore_with(rspice_formats::project_results::ProjectAnalysisResult::into_analysis)
        .unwrap();
    restored.runs[0].validate_provenance().unwrap();
    data
}
fn voltage(data: &Value) -> f64 {
    let a = &data["results"]["runs"][0]["analyses"][0];
    a["dc_op"]["node_voltages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "V(OUT)")
        .unwrap()["value"]
        .as_f64()
        .unwrap()
}
fn control(root: &Path, body: &str) -> Value {
    fs::write(
        root.join("circuits/control.cir"),
        CIRCUIT.replace(".end", &format!("{body}\n.end")),
    )
    .unwrap();
    let output = command(root)
        .args([
            "run",
            "circuits/control.cir",
            "-o",
            "control.json",
            "-f",
            "json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    common::read_json(&root.join("control.json"))
}
fn control_voltage(data: &Value) -> f64 {
    data["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["descriptor"]["canonicalName"] == "v(out)")
        .unwrap()["values"]["samples"][0]
        .as_f64()
        .unwrap()
}

#[test]
fn sweep_and_corner_points_match_expanded_decks_and_the_planned_order() {
    let root = common::test_dir("study-family");
    let mut doc = fixture(
        &root,
        json!({"kind":"sweep","parameter":"r","values":[1500,1000,500]}),
    );
    fs::write(root.join("circuits/corners.lib"),".lib high\n.param r=1500\n.endl high\n.lib typ\n.param r=1000\n.endl typ\n.lib low\n.param r=500\n.endl low\n").unwrap();
    for corner in [false, true] {
        if corner {
            doc["axis"] =
                json!({"kind":"corner","library":"corners.lib","sections":["high","typ","low"]});
            save(&root, &doc);
        }
        let plan = verify(&run(&root, "plan"), 0);
        assert_eq!(plan["point_count"], 3);
        assert_eq!(plan["task_count"], 3);
        let summary = verify(&run(&root, "run"), 0);
        let manifest = common::read_json(&root.join("out.json"));
        assert_eq!(manifest["schema"], "rspice.study.index");
        assert_eq!(manifest["schema_version"], 1);
        assert_eq!(manifest["points"], summary["points"]);
        for (i, (r, section)) in [(1500, "high"), (1000, "typ"), (500, "low")]
            .into_iter()
            .enumerate()
        {
            let item = &manifest["points"][i];
            assert_eq!(item["index"], i);
            assert_eq!(
                item["snapshot_digest"],
                plan["points"][i]["snapshot_digest"]
            );
            let retained = point(&root, item);
            let card = if corner {
                format!(".lib \"corners.lib\" {section}\n.op")
            } else {
                format!(".param r={r}\n.op")
            };
            assert_eq!(voltage(&retained), control_voltage(&control(&root, &card)));
            assert!((voltage(&retained) - 1000.0 / (2.0 * f64::from(r) + 1000.0)).abs() < 1e-12);
        }
    }
}

#[test]
fn indexed_draws_match_authored_monte_carlo_and_replay_the_same_stream() {
    let root = common::test_dir("study-draw");
    let mut doc = fixture(
        &root,
        json!({"kind":"monte_carlo","parameters":["r","load"],"seed":77,"start":3,"trials":4,"distribution":"uniform","spread":0.1}),
    );
    for (law, authored) in [("uniform", "uniform"), ("gaussian", "gaussian")] {
        doc["axis"]["distribution"] = json!(law);
        save(&root, &doc);
        let batch = verify(&run(&root, "run"), 0);
        let oracle = control(
            &root,
            &format!(".mc 4 {authored} 0.1 START 3 SEED 77 PARAMS r load"),
        );
        let nominal = oracle["payload"]["statistics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "V(OUT)")
            .unwrap();
        for i in 0..4 {
            let item = &batch["points"][i];
            assert_eq!(item["coordinate"]["trial"], i + 3);
            assert_eq!(item["coordinate"]["seed"], 77);
            assert_eq!(
                voltage(&point(&root, item)),
                nominal["samples"][i].as_f64().unwrap()
            );
        }
        let plan = verify(&run(&root, "plan"), 0);
        assert_eq!(
            plan["points"][0]["coordinate"],
            batch["points"][0]["coordinate"]
        );
    }
}

#[test]
fn verification_failure_skips_only_its_dependents_and_later_points_still_run() {
    let root = common::test_dir("study-failed-point");
    let mut doc = fixture(
        &root,
        json!({"kind":"sweep","parameter":"r","values":[500,1500]}),
    );
    doc["tasks"] = json!([
        {"id":"response","depends_on":["bias"],"analysis":{"Ac":{"start_freq":1.0,"stop_freq":1000.0,"points_per_unit":5,"sweep":"Decade"}}},
        {"id":"bias","analysis":"DcOp"}
    ]);
    save(&root, &doc);
    fs::write(
        root.join("circuits/main.cir"),
        CIRCUIT.replace(
            ".end",
            ".assert rail expr='V(out)' max=0.4 level=error\n.end",
        ),
    )
    .unwrap();
    let output = run(&root, "run");
    let summary = verify(&output, 3);
    assert_eq!(summary["success"], false);
    assert_eq!(summary["task_count"], 4);
    let first = point(&root, &summary["points"][0]);
    let second = point(&root, &summary["points"][1]);
    assert_eq!(first["task_outcomes"][0]["status"], "failed");
    assert_eq!(first["task_outcomes"][1]["status"], "skipped");
    assert_eq!(second["task_outcomes"][1]["status"], "passed");
    assert_eq!(first["results"]["runs"][0]["analyses"][0]["success"], true);
    assert_eq!(common::read_json(&root.join("out.json"))["success"], false);
    let diagnostics = String::from_utf8(output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(
        diagnostics
            .iter()
            .any(|event| event["event"] == "task_started" && event["point_index"] == 1)
    );
}

#[test]
fn failed_reruns_protect_the_complete_previous_set_and_all_inputs() {
    let root = common::test_dir("study-failed-set");
    let mut doc = fixture(
        &root,
        json!({"kind":"sweep","parameter":"r","values":[500,1500]}),
    );
    let original = verify(&run(&root, "run"), 0);
    let manifest = fs::read(root.join("out.json")).unwrap();
    let intact = || {
        assert_eq!(fs::read(root.join("out.json")).unwrap(), manifest);
        for row in original["points"].as_array().unwrap() {
            point(&root, row);
        }
    };
    fs::write(root.join("study.json"), "{").unwrap();
    assert!(!run(&root, "run").status.success());
    intact();
    save(&root, &doc);
    for limit in [
        "max_batch_runs = 1",
        "max_matrix_unknowns = 1",
        "max_expanded_source_bytes = 155",
    ] {
        fs::write(root.join("config.toml"), format!("[resources]\n{limit}\n")).unwrap();
        verify(&run(&root, "run"), 75);
        intact();
    }
    fs::write(root.join("config.toml"), "").unwrap();
    let largest = original["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            fs::metadata(root.join(item["path"].as_str().unwrap()))
                .unwrap()
                .len()
        })
        .max()
        .unwrap();
    doc["retention"] = json!({"runs_kept":1,"disk_per_run_bytes":largest+4096});
    save(&root, &doc);
    verify(&run(&root, "run"), 75);
    intact();
    doc["axis"] = json!({"kind":"corner","library":"process.lib","sections":["typ","absent"]});
    save(&root, &doc);
    fs::write(
        root.join("circuits/process.lib"),
        ".lib typ\n.param r=500\n.endl typ\n",
    )
    .unwrap();
    let no_solve = run(&root, "run");
    assert!(!no_solve.status.success());
    assert!(
        !String::from_utf8(no_solve.stderr)
            .unwrap()
            .contains("task_started")
    );
    intact();
    doc["axis"] = json!({"kind":"sweep","parameter":"r","values":[500,1500]});
    save(&root, &doc);
    let alias = command(&root)
        .args([
            "study",
            "run",
            "study.json",
            "-o",
            "circuits/params.inc",
            "--json",
        ])
        .output()
        .unwrap();
    verify(&alias, 2);
    assert_eq!(
        fs::read_to_string(root.join("circuits/params.inc")).unwrap(),
        ".param r=1k q=2*r load=1k\n"
    );
    intact();
}

#[test]
fn malformed_axes_and_batch_or_source_amplification_fail_in_preflight() {
    let root = common::test_dir("study-axis-refusal");
    let mut doc = fixture(
        &root,
        json!({"kind":"sweep","parameter":"r","values":[1,2]}),
    );
    for axis in [
        json!({"kind":"sweep","parameter":"r","values":[]}),
        json!({"kind":"sweep","parameter":"r\n.end","values":[1.0]}),
        json!({"kind":"sweep","parameter":"absent","values":[1.0]}),
        json!({"kind":"corner","library":"a.lib","sections":[]}),
        json!({"kind":"corner","library":"x\"\n.end","sections":["typ"]}),
        json!({"kind":"monte_carlo","parameters":["r","R"],"seed":7,"trials":1,"distribution":"uniform","spread":0.1}),
        json!({"kind":"monte_carlo","parameters":["r"],"seed":7,"trials":1,"distribution":"gaussian","spread":-0.5}),
    ] {
        doc["axis"] = axis;
        save(&root, &doc);
        let output = run(&root, "check");
        assert!(!output.status.success(), "{doc}");
        assert!(!root.join("out.json").exists());
    }
    doc["axis"] = json!({"kind":"sweep","parameter":"r","values":[1,2]});
    doc["tasks"] = json!([{"id":"a","analysis":"DcOp"},{"id":"b","analysis":"DcOp"}]);
    save(&root, &doc);
    for ceiling in ["max_batch_runs = 3", "max_dependency_source_bytes = 36"] {
        fs::write(
            root.join("config.toml"),
            format!("[resources]\n{ceiling}\n"),
        )
        .unwrap();
        let output = run(&root, "run");
        verify(&output, 75);
        assert!(
            !String::from_utf8(output.stderr)
                .unwrap()
                .contains("task_started")
        );
    }
    assert!(!root.join("out.json").exists());
}

#[test]
fn automatic_member_destinations_are_checked_against_later_corner_dependencies() {
    let root = common::test_dir("study-linked-member");
    fixture(
        &root,
        json!({"kind":"corner","library":"parts.lib","sections":["typ","slow"]}),
    );
    fs::write(root.join("circuits/parts.lib"),".lib typ\n.param r=700\n.endl typ\n.lib slow\n.include ../out.json.point-000001.json\n.endl slow\n").unwrap();
    let source = root.join("out.json.point-000001.json");
    fs::write(&source, ".param r=1100\n").unwrap();
    let output = run(&root, "run");
    verify(&output, 2);
    assert_eq!(fs::read_to_string(source).unwrap(), ".param r=1100\n");
    assert!(!root.join("out.json").exists());
    assert!(
        !String::from_utf8(output.stderr)
            .unwrap()
            .contains("task_started")
    );
}

#[test]
fn conditional_sources_and_derived_values_follow_each_binding_even_in_includes() {
    let root = common::test_dir("study-conditional");
    let mut doc = fixture(
        &root,
        json!({"kind":"sweep","parameter":"k","values":[1000,2000]}),
    );
    let params = ".param k=1k\n.param twice={k*2}\n";
    fs::write(root.join("circuits/params.inc"), params).unwrap();
    for params in [params, ".include params.inc\n"] {
        fs::write(root.join("circuits/main.cir"),format!("conditional sources\n{params}.if (k>1500)\nV1 in 0 10\n.else\nV1 in 0 1\n.endif\nR1 in out {{twice}}\nR2 out 0 1k\n.end\n")).unwrap();
        doc["axis"] = json!({"kind":"sweep","parameter":"k","values":[1000,2000]});
        save(&root, &doc);
        let sweep = verify(&run(&root, "run"), 0);
        assert_eq!(voltage(&point(&root, &sweep["points"][0])), 1.0 / 3.0);
        assert_eq!(voltage(&point(&root, &sweep["points"][1])), 2.0);
        doc["axis"] = json!({"kind":"monte_carlo","parameters":["k"],"seed":77,"start":1,"trials":6,"distribution":"worst_case","spread":0.75});
        save(&root, &doc);
        let batch = verify(&run(&root, "run"), 0);
        let mut levels = std::collections::HashSet::new();
        for item in batch["points"].as_array().unwrap() {
            let k = item["coordinate"]["parameters"]["K"].as_f64().unwrap();
            let input = if k > 1500.0 { 10.0 } else { 1.0 };
            levels.insert(k.to_bits());
            assert!(
                (voltage(&point(&root, item)) - input * 1000.0 / (2.0 * k + 1000.0)).abs() < 1e-12
            );
        }
        assert_eq!(levels.len(), 2);
    }
}
