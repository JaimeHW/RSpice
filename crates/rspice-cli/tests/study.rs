mod common;

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("--config")
        .arg(root.join("config.toml"))
        .args(["--quiet", "--error-format", "json"])
        .args(args)
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

fn fixture(root: &Path) -> Value {
    std::fs::write(root.join("config.toml"), "").unwrap();
    std::fs::create_dir(root.join("circuits")).unwrap();
    std::fs::write(
        root.join("circuits/divider.cir"),
        "Study circuit\n.include \"resistors.inc\"\nV1 in 0 DC 1 AC 1\n.end\n",
    )
    .unwrap();
    std::fs::write(
        root.join("circuits/resistors.inc"),
        "R1 in out 1k\nR2 out 0 1k\n",
    )
    .unwrap();
    json!({
        "schema_version": 2,
        "id": "54dac9d3-e7c4-46d3-b2ae-9db058426b19",
        "circuit": {"path": "circuits/divider.cir"},
        "tasks": [
            {"id": "response", "depends_on": ["bias"], "analysis": {"Ac": {
                "start_freq": 1.0, "stop_freq": 1000.0, "points_per_unit": 5, "sweep": "Decade"
            }}},
            {"id": "bias", "analysis": "DcOp"}
        ]
    })
}

fn save(root: &Path, document: &Value) -> std::path::PathBuf {
    let path = root.join("study.json");
    std::fs::write(&path, serde_json::to_vec_pretty(document).unwrap()).unwrap();
    path
}

#[test]
fn unavailable_analysis_rejects_a_study_before_publication() {
    let root = common::test_dir("study-hbac");
    let path = save(&root, &fixture(&root));
    let result = root.join("result.json");
    std::fs::write(root.join("circuits/resistors.inc"), "R1 in 0 1k\n.hbac\n").unwrap();
    for mode in ["check", "plan", "run"] {
        let mut args = vec!["study", mode, path.to_str().unwrap(), "--json"];
        if mode == "run" {
            args.extend(["--output", result.to_str().unwrap()]);
        }
        let output = invoke(&root, &args);
        assert_eq!(output.status.code(), Some(69), "{mode} {output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["capability"], "analysis.unrun_card");
        assert_eq!(error["error"]["line"], 2);
        assert!(!result.exists());
    }
}

#[test]
fn study_check_and_plan_capture_relative_sources_and_stable_execution_order() {
    let root = common::test_dir("study-plan");
    let mut document = fixture(&root);
    let path = save(&root, &document);
    let output = invoke(&root, &["study", "plan", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let first: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(first["schema"], "rspice.study.plan");
    assert_eq!(first["valid"], true);
    assert_eq!(first["task_count"], 2);
    assert_eq!(first["tasks"][0]["id"], "bias");
    assert_eq!(
        first["tasks"][1]["dependency_ids"][0],
        first["tasks"][0]["instance_id"]
    );
    document["tasks"].as_array_mut().unwrap().reverse();
    save(&root, &document);
    let output = invoke(&root, &["study", "plan", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{output:?}");
    let reordered: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(first["snapshot_digest"], reordered["snapshot_digest"]);
    assert_eq!(first["tasks"], reordered["tasks"]);
    let output = invoke(&root, &["study", "check", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{output:?}");
    let checked: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(checked["schema"], "rspice.study.check");
    assert_eq!(first["snapshot_digest"], checked["snapshot_digest"]);
    assert!(checked["tasks"].is_null());
    std::fs::write(
        root.join("circuits/resistors.inc"),
        "R1 in out 2k\nR2 out 0 1k\n",
    )
    .unwrap();
    let output = invoke(&root, &["study", "plan", path.to_str().unwrap(), "--json"]);
    let changed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_ne!(changed["source_digest"], first["source_digest"]);
}

#[test]
fn study_refusals_are_structured_and_keep_source_locations() {
    let root = common::test_dir("study-errors");
    let mut document = fixture(&root);
    document["tasks"][0]["analysis"]["Ac"]["pointz"] = json!(12);
    let path = save(&root, &document);
    let output = invoke(&root, &["study", "check", path.to_str().unwrap(), "--json"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "study.invalid_input");
    assert!(String::from_utf8_lossy(&output.stdout).contains("pointz"));
    document["tasks"][0]["analysis"]["Ac"]
        .as_object_mut()
        .unwrap()
        .remove("pointz");
    document["tasks"][1]["depends_on"] = json!(["response"]);
    save(&root, &document);
    let output = invoke(&root, &["study", "plan", path.to_str().unwrap(), "--json"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    document["tasks"][1]
        .as_object_mut()
        .unwrap()
        .remove("depends_on");
    save(&root, &document);
    let included = root.join("circuits/resistors.inc");
    std::fs::write(&included, "R1 in out 1k\nRbroken\n").unwrap();
    let output = invoke(&root, &["study", "check", path.to_str().unwrap(), "--json"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["line"], 2);
    // Legacy Syntax carries its source path in its message; typed parser
    // failures use the separate location fields. Neither may lose the owner.
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("resistors.inc")
    );
}

#[test]
fn study_inspection_honors_input_budgets_quiet_mode_and_discovery() {
    let root = common::test_dir("study-budget");
    let document = fixture(&root);
    let path = save(&root, &document);
    let output = invoke(&root, &["study", "check", path.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    let output = invoke(&root, &["capabilities", "--json"]);
    let capabilities: Value = serde_json::from_slice(&output.stdout).unwrap();
    let study = capabilities["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "study_files")
        .unwrap();
    assert_eq!(study["support"]["status"], "partial");
    std::fs::write(
        root.join("config.toml"),
        "[resources]\nmax_netlist_bytes = 1\n",
    )
    .unwrap();
    let output = invoke(&root, &["study", "check", path.to_str().unwrap(), "--json"]);
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["resource"], "netlist_bytes");
}

#[test]
fn study_run_publishes_validated_native_evidence_and_json_progress() {
    let root = common::test_dir("study-run");
    let mut document = fixture(&root);
    document["tasks"].as_array_mut().unwrap().extend([
        json!({"id": "spectrum", "depends_on": ["waveform"], "analysis": {"Fft": {"request": {
            "output": "V(out)", "points": 16, "window": "RECT", "start": 0.0, "stop": 0.001
        }}}}),
        json!({"id": "waveform", "analysis": {"Transient": {
            "step_time": 0.00001, "stop_time": 0.001, "start_time": 0.0, "max_timestep": 0.00001, "uic": false
        }}}),
    ]);
    let path = save(&root, &document);
    let destination = root.join("result.json");
    // A successful publication renews an existing result through the same
    // destination registry as run and check.
    std::fs::write(&destination, b"previous study").unwrap();
    let output = invoke(
        &root,
        &[
            "study",
            "run",
            path.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
            "--progress-json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["schema"], "rspice.study.run");
    assert_eq!(summary["task_count"], 4);
    let events: Vec<Value> = String::from_utf8(output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let starts: Vec<&str> = events
        .iter()
        .filter(|event| event["event"] == "task_started")
        .map(|event| event["task"].as_str().unwrap())
        .collect();
    assert_eq!(starts, ["bias", "response", "waveform", "spectrum"]);
    let artifact: Value = serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
    assert_eq!(artifact["schema"], "rspice.study.results");
    assert_eq!(
        artifact["preparation"]["snapshot_digest"],
        summary["snapshot_digest"]
    );
    assert_eq!(artifact["executed_netlists"].as_object().unwrap().len(), 4);
    let retained: rspice_formats::project_results::ProjectSimulationResults =
        serde_json::from_value(artifact["results"].clone()).unwrap();
    retained.validate().unwrap();
    let restored = retained
        .restore_with(rspice_formats::project_results::ProjectAnalysisResult::into_analysis)
        .unwrap();
    let run = &restored.runs[0];
    assert_eq!(run.analyses.len(), 4);
    assert!(run.success);
    run.validate_provenance().unwrap();
    let output_voltage = run.analyses[0]
        .dc_op
        .as_ref()
        .unwrap()
        .node_voltages
        .iter()
        .find(|value| value.name.eq_ignore_ascii_case("V(out)"))
        .unwrap_or_else(|| panic!("{:?}", run.analyses[0].dc_op));
    assert!((output_voltage.value - 0.5).abs() < 1e-12);
    assert_eq!(
        run.analyses[3].analysis_type,
        rspice_results::analysis_type::AnalysisType::Fourier
    );
}

#[test]
fn study_run_protects_inputs_and_preserves_outputs_on_storage_failure() {
    let root = common::test_dir("study-publication");
    let mut document = fixture(&root);
    let path = save(&root, &document);
    let included = root.join("circuits/resistors.inc");
    let original = std::fs::read(&included).unwrap();
    let output = invoke(
        &root,
        &[
            "study",
            "run",
            path.to_str().unwrap(),
            "--output",
            included.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(std::fs::read(&included).unwrap(), original);
    document["save_policy"] = json!({
        "output_selection_mode": "save_all", "live_streaming_enabled": false,
        "retain_failure_diagnostics": false
    });
    document["retention"] = json!({"runs_kept": 1, "disk_per_run_bytes": 5000});
    save(&root, &document);
    let destination = root.join("result.json");
    std::fs::write(&destination, "previous result").unwrap();
    let names = || {
        std::fs::read_dir(&*root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = names();
    let output = invoke(
        &root,
        &[
            "study",
            "run",
            path.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(&destination).unwrap(),
        "previous result"
    );
    assert_eq!(
        before,
        names(),
        "abandoned publication leaves no staging files"
    );
}

#[test]
fn stability_studies_publish_unavailable_margins_without_a_false_verdict() {
    for (case, gain, start, stop) in [
        ("one-pole", -1000.0, 1e5, 1e7),
        ("truncated-band", -1000.0, 10.0, 1000.0),
        ("zero-loop", 0.0, 10.0, 1000.0),
    ] {
        let root = common::test_dir(&format!("study-stb-{case}"));
        let mut document = fixture(&root);
        std::fs::write(
            root.join("circuits/divider.cir"),
            format!("Stability readouts\nE1 EO 0 CTRL 0 {gain}\nVP EO X 0\nR1 X CTRL 1k\nC1 CTRL 0 159.154943091895n\n.end\n"),
        ).unwrap();
        document["tasks"] = json!([{ "id": "loop", "analysis": {"Stb": {
            "probe_node": "VP", "start_freq": start, "stop_freq": stop,
            "sweep": "Decade", "points_per_decade": 10, "compute_nyquist": true
        }}}]);
        let path = save(&root, &document);
        let destination = root.join("result.json");
        let output = invoke(
            &root,
            &[
                "study",
                "run",
                path.to_str().unwrap(),
                "-o",
                destination.to_str().unwrap(),
                "--json",
            ],
        );
        assert!(output.status.success(), "{case}: {output:?}");
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(summary["success"], true, "{case}");
        let artifact: Value = serde_json::from_slice(&std::fs::read(destination).unwrap()).unwrap();
        let retained: rspice_formats::project_results::ProjectSimulationResults =
            serde_json::from_value(artifact["results"].clone()).unwrap();
        retained.validate().unwrap();
        let restored = retained
            .restore_with(rspice_formats::project_results::ProjectAnalysisResult::into_analysis)
            .unwrap();
        let run = &restored.runs[0];
        assert!(run.success, "{case}");
        run.validate_provenance().unwrap();
        let analysis = &run.analyses[0];
        assert!(!analysis.waveforms.is_empty(), "{case}");
        let gain_margin = analysis
            .measurements
            .iter()
            .find(|measurement| measurement.name == "stb_gain_margin_db")
            .unwrap();
        assert_eq!(gain_margin.value, None, "{case}");
        assert!(!gain_margin.passed, "unavailable is not a passing margin");
        assert!(gain_margin.error.is_some(), "{case}");
        assert_eq!(
            gain_margin.units.as_ref().unwrap().value.symbol(),
            Some("dB")
        );
        let rspice_results::analysis_payload::AnalysisResultPayload::Stb { response } =
            analysis.result_payload.as_ref().unwrap()
        else {
            panic!("STB evidence")
        };
        assert_eq!(response.margins.gain_margin, None);
        if case != "one-pole" {
            assert_eq!(response.margins.phase_margin, None);
        }
        if case == "zero-loop" {
            assert_eq!(
                response.margins.dc_loop_gain,
                Some(rspice_core::Complex64::new(0.0, 0.0))
            );
        }
    }
}

#[test]
fn failed_study_measurement_is_not_a_successful_run() {
    for (case, measurement) in [
        ("goal", ".meas tran peak MAX V(out) GOAL=2 TOL=0.01"),
        ("no-event", ".meas tran crossing WHEN V(out)=2 RISE=1"),
    ] {
        let root = common::test_dir(&format!("study-verification-{case}"));
        let mut document = fixture(&root);
        document["tasks"] = json!([{ "id": "waveform", "analysis": {"Transient": {
            "step_time": 0.00001, "stop_time": 0.001, "start_time": 0.0, "max_timestep": 0.00001, "uic": false
        }}}]);
        std::fs::write(
            root.join("circuits/divider.cir"),
            format!(
                "Study measurement\nV1 in 0 DC 1\nR1 in out 1k\nR2 out 0 1k\n{measurement}\n.end\n"
            ),
        )
        .unwrap();
        let path = save(&root, &document);
        let destination = root.join("result.json");
        let output = invoke(
            &root,
            &[
                "study",
                "run",
                path.to_str().unwrap(),
                "-o",
                destination.to_str().unwrap(),
                "--json",
            ],
        );
        assert_eq!(output.status.code(), Some(3), "{case}: {output:?}");
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(summary["success"], false);
        let published = common::read_json(&destination);
        assert_eq!(published["success"], false);
        assert_eq!(published["task_outcomes"], summary["task_outcomes"]);
        let task = &summary["task_outcomes"][0];
        assert_eq!(task["id"], "waveform");
        assert_eq!(task["status"], "failed");
        assert!(task["reason"].as_str().unwrap().contains("measurement"));
        let retained = &published["results"]["runs"][0];
        assert_eq!(retained["success"], false);
        assert_eq!(retained["analyses"][0]["measurements"][0]["passed"], false);
    }
}

#[test]
fn failed_assertion_retains_evidence_skips_descendants_and_runs_independent_tasks() {
    let root = common::test_dir("study-assertions");
    std::fs::write(root.join("config.toml"), "").unwrap();
    let mut study: Value =
        serde_json::from_str(include_str!("fixtures/cli_release/wave.json")).unwrap();
    study["tasks"].as_array_mut().unwrap().extend([
        json!({"id":"spectrum","depends_on":["wave"],"analysis":{"Fft":{"request":{
            "output":"V(out)","points":16,"window":"RECT","start":0.0,"stop":1e-8
        }}}}),
        json!({"id":"after","depends_on":["spectrum"],"analysis":"DcOp"}),
        json!({"id":"independent","analysis":{"Ac":{
            "start_freq":1.0,"stop_freq":1000.0,"points_per_unit":5,"sweep":"Decade"
        }}}),
    ]);
    let path = save(&root, &study);
    let destination = root.join("study-results.json");
    for (level, code) in [("warning", 0), ("error", 3)] {
        std::fs::write(root.join("study.cir"),format!("study\nV1 out 0 DC 1 AC 1\nR1 out 0 1k\n.assert rail expr='V(out)' max=0.5 level={level}\n.end\n")).unwrap();
        let output = invoke(
            &root,
            &[
                "study",
                "run",
                path.to_str().unwrap(),
                "-o",
                destination.to_str().unwrap(),
                "--json",
                "--progress-json",
            ],
        );
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        let artifact = common::read_json(&destination);
        assert_eq!(summary["success"], code == 0);
        assert_eq!(artifact["success"], summary["success"]);
        assert_eq!(artifact["task_outcomes"], summary["task_outcomes"]);
        let retained: rspice_formats::project_results::ProjectSimulationResults =
            serde_json::from_value(artifact["results"].clone()).unwrap();
        retained.validate().unwrap();
        let restored = retained
            .restore_with(rspice_formats::project_results::ProjectAnalysisResult::into_analysis)
            .unwrap();
        let run = &restored.runs[0];
        run.validate_provenance().unwrap();
        assert_eq!(run.success, code == 0);
        assert_eq!(run.analyses.len(), 4);
        let tasks = summary["task_outcomes"].as_array().unwrap();
        assert_eq!(tasks.len(), 4);
        for (task, analysis) in tasks.iter().zip(&run.analyses) {
            let id = task["id"].as_str().unwrap();
            let status = match (code, id) {
                (3, "wave") => "failed",
                (3, "spectrum" | "after") => "skipped",
                _ => "passed",
            };
            assert_eq!(task["status"], status, "{task}");
            assert_eq!(task["success"], status == "passed");
            assert_eq!(analysis.success, status != "skipped");
            let instance = task["instance_id"].as_str().unwrap();
            assert_eq!(
                instance,
                analysis
                    .provenance
                    .as_ref()
                    .unwrap()
                    .source_instance_id()
                    .to_string()
            );
            assert_eq!(
                artifact["executed_netlists"][instance].is_string(),
                status != "skipped"
            );
            if id == "wave" {
                let rail = &analysis.checks.assertions[0];
                assert_eq!(rail.name, "rail");
                assert_eq!(rail.violations[0].start, Some(0.0));
                assert_eq!(rail.violations[0].extreme, Some(1.0));
            }
            if status != "passed" {
                let reason = task["reason"].as_str().unwrap();
                let cause = match id {
                    "wave" => "rail",
                    "spectrum" => "wave",
                    _ => "spectrum",
                };
                assert!(reason.contains(cause), "{task}");
            }
        }
        let diagnostics = String::from_utf8(output.stderr).unwrap();
        let events = diagnostics
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            events
                .iter()
                .filter(|e| e["event"] == "task_skipped")
                .count(),
            if code == 0 { 0 } else { 2 }
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e["event"] == "task_failed")
                .count(),
            usize::from(code == 3)
        );
    }
}

#[test]
fn running_study_cancellation_joins_the_solver_and_keeps_stderr_json() {
    let root = common::test_dir("study-cancel-solver");
    let mut document = fixture(&root);
    document["tasks"] = json!([{ "id": "waveform", "analysis": {"Transient": {
        "step_time": 1e-6, "stop_time": 1.0, "start_time": 0.0, "max_timestep": 1e-6, "uic": false
    }}}]);
    let path = save(&root, &document);
    let destination = root.join("result.json");
    std::fs::write(&destination, "previous result").unwrap();
    // Deliberately omit quiet/error-format: progress-json must choose one
    // machine-readable stderr grammar for progress, logs, and terminal errors.
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("--config")
        .arg(root.join("config.toml"))
        .args(["study", "run"])
        .arg(&path)
        .arg("-o")
        .arg(&destination)
        .args(["--json", "--progress-json", "--timeout", "0.1"])
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(124), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(&destination).unwrap(),
        "previous result"
    );
    let events: Vec<Value> = String::from_utf8(output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        events.iter().any(|event| event["event"] == "task_started"),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["error"]["exit_code"] == 124)
    );
}

#[test]
fn optimization_study_prepares_with_custom_limits_and_honors_deadlines() {
    let root = common::test_dir("study-runtime-policy");
    let mut document = fixture(&root);
    document["tasks"] = json!([{ "id": "optimization", "analysis": {"Optimization": {
        "variables": [{"name": "r", "min": 1.0, "max": 2.0, "initial": 1.5}],
        "objective_node": "out", "objective_ref": "0", "goal": "Minimize",
        "target": null, "algorithm": "PatternSearch", "max_iterations": 10,
        "cost_tolerance": 1e-6, "fd_step": 1e-3, "initial_step": 0.1, "min_step": 1e-6
    }} }]);
    let path = save(&root, &document);
    let destination = root.join("result.json");
    std::fs::write(
        root.join("config.toml"),
        "[resources]\nmax_matrix_unknowns = 1000\n",
    )
    .unwrap();
    for command in ["check", "plan"] {
        let output = invoke(&root, &["study", command, path.to_str().unwrap(), "--json"]);
        assert!(output.status.success(), "{output:?}");
    }
    std::fs::write(root.join("config.toml"), "").unwrap();
    let output = invoke(
        &root,
        &[
            "study",
            "run",
            path.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
            "--timeout",
            "0.000000001",
        ],
    );
    assert_eq!(output.status.code(), Some(124), "{output:?}");
    assert!(!destination.exists());
}

#[test]
fn structured_sweep_gap_has_a_capability_exit_status() {
    let root = common::test_dir("study-sweep-capability");
    let mut document = fixture(&root);
    document["tasks"] = json!([{ "id": "sweep", "analysis": "Parametric" }]);
    let path = save(&root, &document);
    let output = invoke(&root, &["study", "check", path.to_str().unwrap(), "--json"]);
    assert_eq!(output.status.code(), Some(69), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["capability"], "study.structured_sweeps");
}

#[test]
fn study_run_enforces_captured_execution_limits_without_replacing_output() {
    let root = common::test_dir("study-execution-limits");
    let document = fixture(&root);
    let path = save(&root, &document);
    let destination = root.join("result.json");
    std::fs::write(&destination, "previous result").unwrap();
    let baseline = invoke(&root, &["study", "plan", path.to_str().unwrap(), "--json"]);
    assert!(baseline.status.success(), "{baseline:?}");
    let baseline: Value = serde_json::from_slice(&baseline.stdout).unwrap();
    for (setting, resource, limit) in [
        ("max_matrix_unknowns", "matrix_unknowns", 2),
        ("max_result_values", "result_values", 1),
    ] {
        std::fs::write(
            root.join("config.toml"),
            format!("[resources]\n{setting} = {limit}\n"),
        )
        .unwrap();
        let planned = invoke(&root, &["study", "plan", path.to_str().unwrap(), "--json"]);
        assert!(planned.status.success(), "{planned:?}");
        let planned: Value = serde_json::from_slice(&planned.stdout).unwrap();
        assert_eq!(planned["execution_limits"][setting], limit);
        assert_ne!(planned["snapshot_digest"], baseline["snapshot_digest"]);
        let output = invoke(
            &root,
            &[
                "study",
                "run",
                path.to_str().unwrap(),
                "--output",
                destination.to_str().unwrap(),
                "--json",
            ],
        );
        assert_eq!(output.status.code(), Some(75), "{setting}: {output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["resource"], resource, "{error}");
        assert_eq!(error["error"]["limit"], limit, "{error}");
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "previous result"
        );
    }
}

#[test]
fn standalone_advanced_studies_inherit_solver_and_frequency_budgets() {
    let root = common::test_dir("study-advanced-execution-limits");
    let mut document = fixture(&root);
    let circuit = root.join("circuits/divider.cir");
    let destination = root.join("result.json");
    let statistics = rspice_core::library::adapt_spectre_model_library(
        Path::new("statistics.scs"),
        "parameters rval=1000\nstatistics {\n mismatch {\n  vary rval dist=gauss std=10\n }\n}\n",
    )
    .unwrap();
    let mismatch_source =
        format!("Mismatch policy\n{statistics}V1 in 0 1\nR1 in out {{rval}}\nR2 out 0 1k\n.end\n");
    let cases = [
        (
            "tf",
            "Transfer policy\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.end\n",
            json!({"Tf": {
                "input_source": "V1", "output_expression": "V(out)",
                "transfer_gain": true, "input_resistance": true, "output_resistance": true,
                "normalization": "none", "accuracy": "balanced"
            }}),
        ),
        (
            "stb",
            "Stability policy\nE1 eo 0 n3 0 -1000\nVPROBE eo x 0\nR1 x n1 1k\nC1 n1 0 159.154943091895n\nE2 b1 0 n1 0 1\nR2 b1 n2 1k\nC2 n2 0 159.154943091895n\nE3 b2 0 n2 0 1\nR3 b2 n3 1k\nC3 n3 0 159.154943091895n\n.end\n",
            json!({"Stb": {
                "probe_node": "VPROBE", "start_freq": 100.0, "stop_freq": 100000.0,
                "sweep": "Decade", "points_per_decade": 20, "compute_nyquist": true
            }}),
        ),
        (
            "sp",
            "Scattering policy\nR1 in out 50\nR2 out 0 50\n.end\n",
            json!({"SParameter": {
                "start_freq": 10.0, "stop_freq": 1000.0, "points_per_unit": 3,
                "sweep": "Linear", "z0": 50.0, "do_noise": true,
                "ports": [{"node_pos": "in", "node_neg": "0", "z0": null},
                          {"node_pos": "out", "node_neg": "0", "z0": null}]
            }}),
        ),
        (
            "disto",
            "Distortion policy\nV1 in 0 DC 0.2 DISTOF1 1 0\nR1 in out 1k\nD1 out 0 dm\n.model dm D(IS=1e-12 N=1)\n.end\n",
            json!({"Disto": {
                "start_freq": 10.0, "stop_freq": 1000.0, "points_per_unit": 3,
                "sweep": "Linear", "f2_over_f1": null
            }}),
        ),
        (
            "dcmatch",
            mismatch_source.as_str(),
            json!({"DcMismatch": {
                "output_expression": "V(out)", "sigma_multiplier": 1.0, "contributor_limit": 0,
                "include_process": false, "include_mismatch": true, "normalized_contributions": true
            }}),
        ),
    ];
    for (name, source, analysis) in cases {
        std::fs::write(&circuit, source).unwrap();
        document["tasks"] = json!([{ "id": name, "analysis": analysis }]);
        let path = save(&root, &document);
        std::fs::write(
            root.join("config.toml"),
            "[resources]\nmax_matrix_unknowns = 100\n",
        )
        .unwrap();
        let run = || {
            invoke(
                &root,
                &[
                    "study",
                    "run",
                    path.to_str().unwrap(),
                    "--output",
                    destination.to_str().unwrap(),
                    "--json",
                ],
            )
        };
        let success = run();
        assert!(success.status.success(), "{name}: {success:?}");
        let published = std::fs::read(&destination).unwrap();
        for (setting, resource, limit) in [
            ("max_matrix_unknowns", "matrix_unknowns", 1),
            ("max_result_values", "result_values", 1),
        ] {
            std::fs::write(
                root.join("config.toml"),
                format!("[resources]\n{setting} = {limit}\n"),
            )
            .unwrap();
            let failure = run();
            assert_eq!(
                failure.status.code(),
                Some(75),
                "{name} {setting}: {failure:?}"
            );
            let error: Value = serde_json::from_slice(&failure.stderr).unwrap();
            assert_eq!(error["error"]["resource"], resource, "{name}: {error}");
            assert_eq!(error["error"]["limit"], limit, "{name}: {error}");
            assert_eq!(std::fs::read(&destination).unwrap(), published);
        }
    }
}

#[test]
fn output_sampling_budget_failures_preserve_exit_code_and_existing_artifact() {
    let root = common::test_dir("output-sampling-budget");
    let mut document = fixture(&root);
    let circuit = "Sampling policy\nV1 in 0 SIN(0 .1 1k)\nR1 in out 1k\nR2 out 0 1k\n.options OUTPUT INITIAL_INTERVAL=100n\n";
    let path = root.join("circuits/divider.cir");
    let destination = root.join("result.json");
    std::fs::write(
        root.join("config.toml"),
        "[resources]\nmax_result_values=1024\n",
    )
    .unwrap();
    document["tasks"] = json!([{ "id": "bias", "analysis": "DcOp" }, { "id": "orbit", "depends_on": ["bias"], "analysis": {"Pss": {
        "fundamental_freq": 1000.0, "tone_sources": ["V1"],
        "tstab_periods": 0, "points_per_period": 64,
        "tolerance": 1e-6, "num_harmonics": 3
    }}}]);
    let study_path = save(&root, &document);
    for study in [false, true] {
        std::fs::write(&destination, "previous result").unwrap();
        std::fs::write(
            &path,
            format!(
                "{circuit}{}.end\n",
                if study {
                    ""
                } else {
                    ".tran 10u 1m\n.print tran V(out)\n"
                }
            ),
        )
        .unwrap();
        let output = if study {
            invoke(
                &root,
                &[
                    "study",
                    "run",
                    study_path.to_str().unwrap(),
                    "-o",
                    destination.to_str().unwrap(),
                    "--json",
                ],
            )
        } else {
            invoke(
                &root,
                &[
                    "run",
                    path.to_str().unwrap(),
                    "-o",
                    destination.to_str().unwrap(),
                ],
            )
        };
        if !study {
            // A transient's rows go to its results store, which the disk bounds, not the
            // result-value cap: the run writes all 10,001 sampled points.
            assert!(output.status.success(), "{output:?}");
            let published = std::fs::read(&destination).unwrap();
            assert!(
                published
                    .windows(b"No. Points: 10001\n".len())
                    .any(|line| line == b"No. Points: 10001\n"),
                "the rawfile holds every sampled point"
            );
            continue;
        }
        assert_eq!(output.status.code(), Some(75), "study={study}: {output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["resource"], "result_values", "{error}");
        assert_eq!(error["error"]["limit"], 1024);
        assert!(
            error["error"]["requested"].as_u64().unwrap() > 1024,
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "previous result"
        );
    }
}

#[test]
fn periodic_studies_accept_and_enforce_custom_execution_limits() {
    use rspice_simulation::periodic::FrequencySweep;
    use rspice_simulation::periodic::{PacRunConfig, PnoiseRunConfig, PxfRunConfig};
    let root = common::test_dir("study-periodic-execution-limits");
    let mut document = fixture(&root);
    let source = "Periodic policy\nV1 in 0 SIN(0 .1 1k)\nR1 in out 1k\nR2 out 0 1k\nVPROBE lp lq 0\nLPROBE lq 0 .01\nRPROBE lp 0 1\nP1 p1 0 PORT=1 Z0=50\nP2 p2 0 PORT=2 Z0=50\nRSP p1 p2 1k\n.end\n";
    let qpss = json!({"Qpss": {
        "tones": [
            {"frequency": 1000.0, "harmonics": 1, "source": "V1", "name": null},
            {"frequency": 1414.213562373095, "harmonics": 1, "source": "I1", "name": null}
        ],
        "max_iterations": 100, "relative_tolerance": 1e-6,
        "autonomous": false, "oscillator_node": null,
        "controls": {"initial_state": "dc_operating_point"}
    }});
    let cases = [
        (
            "pss",
            source,
            json!({"Pss": {
                "fundamental_freq": 1000.0, "tone_sources": ["V1", "P1", "P2"],
                "tstab_periods": 0, "points_per_period": 64,
                "tolerance": 1e-6, "num_harmonics": 3
            }}),
        ),
        (
            "hb",
            source,
            json!({"HarmonicBalance": {
                "tones": [{"frequency": 1000.0, "harmonics": 3, "source": null, "name": null}],
                "reltol": 1e-6, "abstol": 1e-12, "max_iterations": 30,
                "damping": 1.0, "oversample": 4, "max_mixing_order": 3,
                "use_krylov": false, "gmres_restart": 30,
                "source_stepping": false, "verbose": false
            }}),
        ),
        (
            "qpss",
            "QP policy\nV1 in 0 DC 0 AC .1\nI1 0 out DC 0 AC .0001\nR1 in out 1k\nR2 out 0 1k\n.end\n",
            qpss,
        ),
    ];
    let destination = root.join("result.json");
    for (name, source, analysis) in cases {
        std::fs::write(root.join("circuits/divider.cir"), source).unwrap();
        document["tasks"] = json!([
            {"id": "bias", "analysis": "DcOp"},
            {"id": name, "depends_on": ["bias"], "analysis": analysis}
        ]);
        if name != "qpss" {
            for (id, analysis, settings) in [
                (
                    "pac",
                    "Pac",
                    json!(PacRunConfig {
                        pss_fundamental_freq: 1000.0,
                        pss_num_harmonics: 3,
                        pss_tolerance: 1e-6,
                        start_freq: 10.0,
                        stop_freq: 100.0,
                        points_per_unit: 3,
                        sweep: FrequencySweep::Linear,
                        sideband_min: -1,
                        sideband_max: 1,
                        input_source: "V1".into(),
                        output_node: Some("out".into()),
                        ..Default::default()
                    }),
                ),
                (
                    "pxf",
                    "Pxf",
                    json!(PxfRunConfig {
                        pss_fundamental_freq: 1000.0,
                        pss_num_harmonics: 3,
                        pss_tolerance: 1e-6,
                        start_freq: 10.0,
                        stop_freq: 100.0,
                        points_per_unit: 3,
                        sweep: FrequencySweep::Linear,
                        max_sideband: 1,
                        input_source: "V1".into(),
                        output_node: "out".into(),
                        ..Default::default()
                    }),
                ),
                (
                    "pnoise",
                    "Pnoise",
                    json!(PnoiseRunConfig {
                        pss_fundamental_freq: 1000.0,
                        pss_num_harmonics: 3,
                        pss_tolerance: 1e-6,
                        start_freq: 10.0,
                        stop_freq: 100.0,
                        points_per_unit: 3,
                        sweep: FrequencySweep::Linear,
                        max_sideband: 1,
                        input_source: "V1".into(),
                        output_node: "out".into(),
                        ..Default::default()
                    }),
                ),
            ] {
                document["tasks"].as_array_mut().unwrap().push(json!({
                    "id": id, "depends_on": [name], "analysis": analysis,
                    "periodic": {"kind": id, "settings": settings}
                }));
            }
        }
        if name != "qpss" {
            let kind = if name == "pss" { "Psp" } else { "Hbsp" };
            let mut analysis = serde_json::Map::new();
            analysis.insert(
                kind.into(),
                json!({
                    "start_freq": 10.0, "stop_freq": 100.0, "points_per_unit": 3,
                    "sweep": "Linear", "ports": [], "max_sideband": 1,
                    "reltol": 1e-6, "abstol": 1e-12, "mixed_mode": false,
                    "noise_parameters": true, "noise_reference": null
                }),
            );
            document["tasks"].as_array_mut().unwrap().push(json!({
                "id": "network", "depends_on": [name], "analysis": analysis
            }));
        }
        if name == "hb" {
            document["tasks"].as_array_mut().unwrap().push(json!({
                "id": "hbnoise", "depends_on": [name], "analysis": {"Hbnoise": {
                    "start_freq": 10.0, "stop_freq": 100.0, "points_per_unit": 3,
                    "sweep": "Linear", "output_node": "out", "output_ref": "0",
                    "input_source": "V1", "max_sideband": 1,
                    "input_sideband": 0, "output_sideband": 0,
                    "integrated_noise": true, "contributor_ranking": true,
                    "noise_figure": true,
                    "noise_reference": {"source_resistor": "R1", "temperature_kelvin": 290.0}
                }}
            }));
        }
        if name == "pss" {
            document["tasks"].as_array_mut().unwrap().push(json!({
                "id": "pstb", "depends_on": [name], "analysis": {"Pstb": {
                    "probe_node": "VPROBE", "start_freq": 10.0, "stop_freq": 100.0,
                    "sweep": "Linear", "points_per_decade": 3, "compute_nyquist": false
                }}
            }));
            document["tasks"].as_array_mut().unwrap().push(json!({
                "id": "spectrum", "depends_on": ["pss"],
                "analysis": {"PssSpectrum": {"num_harmonics": 3}}
            }));
        }
        if name == "qpss" {
            for (id, analysis) in [
                (
                    "qpac",
                    json!({"Qpac": {
                        "start_freq": 10.0, "stop_freq": 100.0, "points_per_unit": 3, "sweep": "Linear",
                        "input_source": "V1", "output_node": "out", "output_ref": "0",
                        "input_lattice": [0, 0], "output_lattice": [0, 0]
                    }}),
                ),
                (
                    "qpxf",
                    json!({"Qpxf": {
                        "start_freq": 10.0, "stop_freq": 100.0, "points_per_unit": 3, "sweep": "Linear",
                        "input_source": "V1", "output_node": "out", "output_ref": "0",
                        "input_lattice": [0, 0], "output_lattice": [0, 0], "group_delay": false
                    }}),
                ),
                (
                    "qpnoise",
                    json!({"Qpnoise": {
                        "start_freq": 10.0, "stop_freq": 100.0, "points_per_unit": 3, "sweep": "Linear",
                        "input_source": "V1", "output_node": "out", "output_ref": "0",
                        "lattice_min": [-1, -1], "lattice_max": [1, 1],
                        "integrated_noise": true, "contributor_ranking": true
                    }}),
                ),
            ] {
                document["tasks"].as_array_mut().unwrap().push(json!({
                    "id": id, "depends_on": ["qpss"], "analysis": analysis
                }));
            }
        }
        let path = save(&root, &document);
        let run = || {
            invoke(
                &root,
                &[
                    "study",
                    "run",
                    path.to_str().unwrap(),
                    "--output",
                    destination.to_str().unwrap(),
                    "--json",
                ],
            )
        };
        std::fs::write(
            root.join("config.toml"),
            "[resources]\nmax_matrix_unknowns = 1000\n",
        )
        .unwrap();
        let success = run();
        assert!(success.status.success(), "{name}: {success:?}");
        let published = std::fs::read(&destination).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[resources]\nmax_result_values = 2\n",
        )
        .unwrap();
        let failure = run();
        assert_eq!(failure.status.code(), Some(75), "{name}: {failure:?}");
        let error: Value = serde_json::from_slice(&failure.stderr).unwrap();
        assert_eq!(
            error["error"]["resource"], "result_values",
            "{name}: {error}"
        );
        assert_eq!(error["error"]["limit"], 2);
        assert_eq!(std::fs::read(&destination).unwrap(), published);
    }
}

#[test]
fn spectral_study_accepts_custom_execution_limits() {
    let root = common::test_dir("study-recorded-fft-limits");
    let mut document = fixture(&root);
    document["tasks"] = json!([
        {"id": "waveform", "analysis": {"Transient": {
            "stop_time": 0.001, "step_time": 1e-5, "start_time": 0.0,
            "max_timestep": 1e-5, "uic": false
        }}},
        {"id": "spectrum", "depends_on": ["waveform"], "analysis": {"Fft": {"request": {
            "output": "V(out)", "points": 16, "window": "RECT", "start": 0.0, "stop": 0.001
        }}}},
        {"id": "harmonics", "depends_on": ["waveform"], "analysis": {"Fourier": {
            "fundamental_freq": 1000.0, "num_harmonics": 3, "output_node": "out",
            "output_ref": "0", "additional_outputs": ["V(in)"],
            "start_time": 0.0, "stop_time": 0.001, "compute_thd": false
        }}}
    ]);
    let path = save(&root, &document);
    let destination = root.join("result.json");
    std::fs::write(
        root.join("config.toml"),
        "[resources]\nmax_matrix_unknowns = 1000\n",
    )
    .unwrap();
    let output = invoke(
        &root,
        &[
            "study",
            "run",
            path.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let saved: Value = serde_json::from_slice(&std::fs::read(destination).unwrap()).unwrap();
    assert_eq!(saved["schema"], "rspice.study.results");
}

#[test]
fn envelope_studies_enforce_custom_limits_and_preserve_existing_output() {
    let root = common::test_dir("study-envelope-limits");
    let mut document = fixture(&root);
    std::fs::write(root.join("circuits/divider.cir"),
        "Envelope policy\nV1 in 0 SIN(0 1 1Meg)\nVmod mod 0 PWL(0 0 4u 0)\nR1 in out 1k\nR2 out 0 1k\n.save V(out)\n.end\n").unwrap();
    let destination = root.join("result.json");
    for multirate in [
        Value::Null,
        json!({"adaptive": false, "collocation_points": [8]}),
    ] {
        document["tasks"] = json!([{ "id": "envelope", "analysis": {"Envelope": {
            "fundamental_freq": 1e6, "num_harmonics": 1, "stop_time": 4e-6,
            "envelope_step": 0.5e-6, "modulation_sources": ["Vmod"], "multirate": multirate
        }}}]);
        let path = save(&root, &document);
        let args = [
            "study",
            "run",
            path.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
        ];
        std::fs::write(
            root.join("config.toml"),
            "[resources]\nmax_matrix_unknowns = 1000\n",
        )
        .unwrap();
        let output = invoke(&root, &args);
        assert!(output.status.success(), "{multirate}: {output:?}");
        let saved: Value = serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
        assert_eq!(saved["schema"], "rspice.study.results");
        for (setting, resource, limit) in [
            ("max_matrix_unknowns", "matrix_unknowns", 1),
            ("max_result_values", "result_values", 1),
        ] {
            std::fs::write(&destination, "previous result").unwrap();
            std::fs::write(
                root.join("config.toml"),
                format!("[resources]\n{setting} = {limit}\n"),
            )
            .unwrap();
            let output = invoke(&root, &args);
            assert_eq!(
                output.status.code(),
                Some(75),
                "{multirate}, {setting}: {output:?}"
            );
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["error"]["resource"], resource, "{error}");
            assert_eq!(error["error"]["limit"], limit, "{error}");
            assert_eq!(
                std::fs::read_to_string(&destination).unwrap(),
                "previous result"
            );
        }
    }
}

#[test]
fn optimization_study_enforces_candidate_history_and_solver_limits() {
    let root = common::test_dir("study-optimization-limits");
    let mut document = fixture(&root);
    std::fs::write(
        root.join("circuits/divider.cir"),
        "Optimization policy\n.param R=1.5\nV1 in 0 1\nR1 in out {R}\nR2 out 0 1\n.end\n",
    )
    .unwrap();
    document["tasks"] = json!([{ "id": "optimization", "analysis": {"Optimization": {
        "variables": [{"name": "R", "min": 1.0, "max": 2.0, "initial": 1.5}],
        "objective_node": "out", "objective_ref": "0", "goal": "Target",
        "target": 0.5, "algorithm": "PatternSearch", "max_iterations": 10,
        "cost_tolerance": 1e-6, "fd_step": 1e-3, "initial_step": 0.25, "min_step": 1e-6
    }}}]);
    let path = save(&root, &document);
    let destination = root.join("result.json");
    let args = [
        "study",
        "run",
        path.to_str().unwrap(),
        "--output",
        destination.to_str().unwrap(),
        "--json",
    ];
    std::fs::write(
        root.join("config.toml"),
        "[resources]\nmax_matrix_unknowns = 1000\n",
    )
    .unwrap();
    let output = invoke(&root, &args);
    assert!(output.status.success(), "{output:?}");
    let saved: Value = serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
    assert_eq!(saved["schema"], "rspice.study.results");
    for (setting, resource) in [
        ("max_matrix_unknowns", "matrix_unknowns"),
        ("max_result_values", "result_values"),
        ("max_batch_runs", "batch_runs"),
    ] {
        std::fs::write(&destination, "previous result").unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!("[resources]\n{setting} = 1\n"),
        )
        .unwrap();
        let output = invoke(&root, &args);
        assert_eq!(output.status.code(), Some(75), "{setting}: {output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["resource"], resource, "{error}");
        assert_eq!(error["error"]["limit"], 1, "{error}");
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "previous result"
        );
    }
}

/// A study of `circuit` (written beside its data files in `circuits/`) with
/// one 3 ns transient.
fn data_file_study(root: &Path, circuit: &str) -> std::path::PathBuf {
    std::fs::write(root.join("config.toml"), "").unwrap();
    std::fs::create_dir_all(root.join("circuits")).unwrap();
    std::fs::write(root.join("circuits/stimulus.cir"), circuit).unwrap();
    save(
        root,
        &json!({
            "schema_version": 2,
            "id": "0b6f0a4e-5f3c-4a39-9a43-3f3c6f0e2c71",
            "circuit": {"path": "circuits/stimulus.cir"},
            "tasks": [{"id": "replay", "analysis": {"Transient": {
                "step_time": 1e-11, "stop_time": 3e-9, "start_time": 0.0,
                "max_timestep": 1e-11, "uic": false
            }}}]
        }),
    )
}

/// Run the study and read the event history its results retain for `node`:
/// each change's time, bit for bit, and its 12-state code.
fn study_events(root: &Path, study: &Path, node: &str) -> Vec<(u64, u64)> {
    fn find<'a>(value: &'a Value, node: &str) -> Option<&'a Value> {
        match value {
            Value::Object(fields) => {
                if fields
                    .get("node_name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.eq_ignore_ascii_case(node))
                    && fields.contains_key("points")
                {
                    return Some(value);
                }
                fields.values().find_map(|field| find(field, node))
            }
            Value::Array(items) => items.iter().find_map(|item| find(item, node)),
            _ => None,
        }
    }
    let destination = root.join("result.json");
    let output = invoke(
        root,
        &[
            "study",
            "run",
            study.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let artifact: Value = serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
    find(&artifact["results"], node)
        .unwrap_or_else(|| panic!("no event history of {node}: {artifact}"))["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| {
            (
                point["time_s"].as_f64().unwrap().to_bits(),
                point["value_code"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn level(bit: bool) -> u64 {
    let value = if bit {
        rspice_core::xspice::DigitalValue::one()
    } else {
        rspice_core::xspice::DigitalValue::zero()
    };
    u64::from(value.event_code())
}

const D_SOURCE_CIRCUIT: &str = "Stimulus file\nV1 in 0 1\nR1 in 0 1k\na_src [d] src\n\
                                .model src d_source (input_file=\"events.txt\")\n.end\n";

/// A `d_source` reads its stimulus file through the prepared run `rspice
/// study run` executes, and the run's events are the file's rows.
#[test]
fn study_run_replays_a_d_source_stimulus_file() {
    let root = common::test_dir("study-d-source");
    let study = data_file_study(&root, D_SOURCE_CIRCUIT);
    std::fs::write(root.join("circuits/events.txt"), "0 0s\n1n 1s\n2n 0s\n").unwrap();
    assert_eq!(
        study_events(&root, &study, "d"),
        [(0.0f64, false), (1e-9, true), (2e-9, false)]
            .map(|(time, bit)| (time.to_bits(), level(bit)))
    );
}

/// A `d_vcd` replays its dump through the same prepared run, at exactly the
/// times the VCD reader gives its ticks.
#[test]
fn study_run_replays_a_d_vcd_dump() {
    let root = common::test_dir("study-d-vcd");
    let study = data_file_study(
        &root,
        "VCD stimulus\nV1 in 0 1\nR1 in 0 1k\na_stim [clk] vstim\n\
         .model vstim d_vcd (file=\"clk.vcd\" signals=\"tb.clk\")\n.end\n",
    );
    let mut vcd = String::from(
        "$timescale 1ps $end\n$scope module tb $end\n$var wire 1 ! clk $end\n$upscope $end\n\
         $enddefinitions $end\n#0\n$dumpvars\n0!\n$end\n",
    );
    for tick in 1..=4u64 {
        vcd.push_str(&format!("#{}\n{}!\n", tick * 500, tick % 2));
    }
    std::fs::write(root.join("circuits/clk.vcd"), &vcd).unwrap();
    let document =
        rspice_core::io::parse_vcd_bytes_with_limits(vcd.as_bytes(), Default::default()).unwrap();
    let expected: Vec<(u64, u64)> = document.signals[0]
        .changes
        .iter()
        .enumerate()
        .map(|(index, change)| {
            let time = document.timescale.seconds_at_tick(change.tick).unwrap();
            (time.to_bits(), level(index % 2 == 1))
        })
        .collect();
    assert_eq!(study_events(&root, &study, "clk"), expected);
}

/// A study's results file holds its run's samples and event changes itself: the run's results
/// store goes with the process, so a file that named the store could not be read. Read after the
/// process has exited, every waveform and event history is written out, nothing names a store
/// segment, and the results check against digests of their own values.
#[test]
fn a_study_results_file_holds_its_samples_after_its_process_exits() {
    fn walk<'a>(value: &'a Value, found: &mut Vec<&'a Value>) {
        match value {
            Value::Object(fields) => {
                assert!(
                    !fields.contains_key("segment"),
                    "the results name a store segment: {value}"
                );
                if fields.contains_key("node_name") {
                    found.push(&fields["points"]);
                }
                if fields.contains_key("x") && fields.contains_key("y") {
                    found.extend([&fields["x"], &fields["y"]]);
                }
                fields.values().for_each(|field| walk(field, found));
            }
            Value::Array(items) => items.iter().for_each(|item| walk(item, found)),
            _ => {}
        }
    }
    let root = common::test_dir("study-self-contained");
    let study = data_file_study(&root, D_SOURCE_CIRCUIT);
    std::fs::write(root.join("circuits/events.txt"), "0 0s\n1n 1s\n2n 0s\n").unwrap();
    let destination = root.join("result.json");
    let output = invoke(
        &root,
        &[
            "study",
            "run",
            study.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let artifact: Value = serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
    let mut held = Vec::new();
    walk(&artifact["results"], &mut held);
    // Two waveforms' axes and samples at least, and the d node's history.
    assert!(held.len() >= 5, "{artifact}");
    for values in held {
        assert!(
            values.as_array().is_some_and(|values| !values.is_empty()),
            "not written out: {values}"
        );
    }
    let results: rspice_formats::project_results::ProjectSimulationResults =
        serde_json::from_value(artifact["results"].clone()).unwrap();
    results.validate().unwrap();
}

/// The stimulus file's bytes are part of the prepared run's identity, and a
/// file the circuit names that cannot be read is refused before anything
/// runs, naming the instance, the parameter and the path.
#[test]
fn study_plans_bind_the_stimulus_file_and_refuse_a_missing_one() {
    let root = common::test_dir("study-data-identity");
    let study = data_file_study(&root, D_SOURCE_CIRCUIT);
    let events = root.join("circuits/events.txt");
    let plan = || {
        let output = invoke(&root, &["study", "plan", study.to_str().unwrap(), "--json"]);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["snapshot_digest"].clone()
    };
    std::fs::write(&events, "0 0s\n1n 1s\n").unwrap();
    let first = plan();
    assert_eq!(first, plan());
    std::fs::write(&events, "0 0s\n1n 0s\n").unwrap();
    assert_ne!(first, plan());

    std::fs::remove_file(&events).unwrap();
    let output = invoke(
        &root,
        &["study", "check", study.to_str().unwrap(), "--json"],
    );
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    for named in ["'A_SRC'", "input_file=\"events.txt\"", "cannot be read"] {
        assert!(message.contains(named), "{named}: {message}");
    }
}

#[test]
fn an_unsupported_or_unowned_check_cannot_disappear_from_study_results() {
    let root = common::test_dir("study-missing-check");
    let path = save(&root, &fixture(&root));
    let result = root.join("existing.json");
    std::fs::write(&result, b"existing").unwrap();
    for card in [
        ".meas op high FIND V(out)",
        ".meas tran peak MAX V(out)",
        ".assert issue expr='V(out)' analyses=tran max=0.1 level=error",
    ] {
        std::fs::write(
            root.join("circuits/resistors.inc"),
            format!("R1 in out 1k\nR2 out 0 1k\n{card}\n"),
        )
        .unwrap();
        for mode in ["check", "plan", "run"] {
            let mut args = vec!["study", mode, path.to_str().unwrap(), "--json"];
            if mode == "run" {
                args.extend(["-o", result.to_str().unwrap()]);
            }
            let output = invoke(&root, &args);
            assert_eq!(output.status.code(), Some(69), "{mode} {card} {output:?}");
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["error"]["capability"], "study.checks");
            assert_eq!(std::fs::read(&result).unwrap(), b"existing");
        }
    }
}
