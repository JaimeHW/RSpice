//! A retained study travels alone. No circuit, input study, project or solver
//! is present when selecting the task and converting its sampled evidence.
mod common;
use common::{passed, read_json, read_numeric_csv, stderr_document, test_dir};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(root)
        .args([
            "--quiet",
            "--error-format",
            "json",
            "--config",
            "config.toml",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn generate(root: &Path, version: u32, tasks: Value, check: &str) -> Value {
    generate_with_card(root, version, tasks, check, "")
}

fn generate_with_card(root: &Path, version: u32, tasks: Value, check: &str, card: &str) -> Value {
    let input = json!({
        "schema_version":version,
        "id":"54dac9d3-e7c4-46d3-b2ae-9db058426b19",
        "circuit":{"path":"divider.cir"},"tasks":tasks
    });
    fs::write(root.join("config.toml"), "").unwrap();
    fs::write(
        root.join("divider.cir"),
        format!(
            "Study circuit\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nR2 out 0 1k\n{card}\n{check}\n.end\n"
        ),
    )
    .unwrap();
    fs::write(root.join("input.json"), input.to_string()).unwrap();
    let out = invoke(root, &["study", "run", "input.json", "-o", "retained.json"]);
    assert_eq!(
        out.status.code(),
        Some(if check.is_empty() { 0 } else { 3 }),
        "{out:?}"
    );
    fs::remove_file(root.join("divider.cir")).unwrap();
    fs::remove_file(root.join("input.json")).unwrap();
    read_json(&root.join("retained.json"))
}

fn inspect(root: &Path, selected: &[&str]) -> Value {
    let mut args = vec!["results", "inspect", "retained.json", "--json"];
    args.extend_from_slice(selected);
    let out = invoke(root, &args);
    passed(&out);
    serde_json::from_slice(&out.stdout).unwrap()
}

fn tasks() -> Value {
    json!([
        {"id":"response","depends_on":["bias"],"analysis":{"Ac":{
            "start_freq":1.0,"stop_freq":1000.0,"points_per_unit":5,"sweep":"Decade"
        }}},
        {"id":"bias","analysis":"DcOp"},
        {"id":"1","analysis":{"DcSweep":{"source_name":"V1","start":0.0,"stop":2.0,"step":0.5}}},
        {"id":"noise","analysis":{"Noise":{
            "output_node":"out","input_source":"V1","start_freq":10.0,
            "stop_freq":10000.0,"points_per_decade":8,"temperature":27.0
        }}}
    ])
}

#[test]
fn native_samples_and_units_survive_a_task_export_without_sources() {
    let root = test_dir("study-export");
    let original = generate(&root, 2, tasks(), "");
    assert_eq!(
        original["preparation"]["tasks"][3]["noise_temperature_kelvin"],
        300.15
    );
    assert_eq!(
        original["study"]["tasks"][3]["analysis"]["Noise"]["temperature"],
        27.0
    );
    let index = inspect(&root, &[]);
    assert_eq!(index["remeasurable"], false);
    let sections = index["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 4);
    for (s, outcome) in sections
        .iter()
        .zip(original["task_outcomes"].as_array().unwrap())
    {
        assert_eq!(s["name"], outcome["id"]);
        assert_eq!(s["instance_id"], outcome["instance_id"]);
        assert_eq!(s["status"], "passed");
    }
    assert_eq!(sections[0]["rows"], 1);
    assert_eq!(sections[1]["axis"]["unit"], "Hz");
    assert_eq!(sections[1]["axis"]["logarithmic"], true);
    assert_eq!(sections[3]["axis"]["logarithmic"], true);
    assert_eq!(sections[3]["signals"][0]["unit"], "V²/Hz");
    let index = inspect(&root, &["--section", "1"]);
    assert_eq!(index["sections"][0]["axis"]["name"], "V1");
    assert_eq!(
        index["excluded_sections"],
        json!(["bias", "response", "noise"])
    );
    for (task, rows) in [("bias", 1), ("1", 5)] {
        passed(&invoke(
            &root,
            &[
                "convert",
                "retained.json",
                "out.csv",
                "--to",
                "csv",
                "--section",
                task,
                "--variables",
                "V(out)",
            ],
        ));
        let (header, data) = read_numeric_csv(&root.join("out.csv"));
        assert_eq!(header[1], "V(OUT)");
        assert_eq!(data.len(), rows);
        for row in data {
            let expected = if task == "bias" {
                0.5
            } else {
                row[0].unwrap() / 2.0
            };
            assert!((row[1].unwrap() - expected).abs() < 1e-9);
        }
    }
    passed(&invoke(
        &root,
        &[
            "convert",
            "retained.json",
            "out.json",
            "--to",
            "json",
            "--section",
            "noise",
        ],
    ));
    let noise = read_json(&root.join("out.json"));
    assert_eq!(
        noise["signals"][0]["values"],
        original["results"]["runs"][0]["analyses"][3]["waveforms"][0]["y"]
    );
    let ac = &original["results"]["runs"][0]["analyses"][1]["waveforms"][4];
    for (format, file) in [
        ("raw", "a.raw"),
        ("ascii", "b.raw"),
        ("csv", "a.csv"),
        ("tsv", "a.tsv"),
        ("json", "a.json"),
        ("hdf5", "a.h5"),
    ] {
        passed(&invoke(
            &root,
            &[
                "convert",
                "retained.json",
                file,
                "--to",
                format,
                "--section",
                "response",
                "--variables",
                "V(out)",
                "--start",
                "10",
            ],
        ));
        passed(&invoke(
            &root,
            &["convert", file, "read.json", "--to", "json"],
        ));
        let read = read_json(&root.join("read.json"));
        let signal = &read["signals"][0];
        assert_eq!(signal["name"], "V(OUT)");
        assert_eq!(signal["unit"], "V");
        let x = ac["x"].as_array().unwrap();
        let start = x.iter().position(|v| v.as_f64().unwrap() >= 10.0).unwrap();
        for part in ["real", "imag"] {
            assert_eq!(
                signal[part].as_array().unwrap().as_slice(),
                &ac["complex"][part].as_array().unwrap()[start..],
                "{format}"
            );
        }
    }
    assert_eq!(read_json(&root.join("retained.json")), original);
}

#[test]
fn noise_exports_preserve_sweep_scale_and_nondefault_deck_temperature() {
    let root = test_dir("study-noise-scale");
    for (sweep, log) in [("octave", true), ("linear", false)] {
        let mut task = tasks()[3].take();
        task["analysis"]["Noise"]["sweep"] = json!(sweep);
        let doc = generate_with_card(&root, 3, json!([task]), "", ".options TEMP=85");
        assert_eq!(
            doc["preparation"]["tasks"][0]["noise_temperature_kelvin"],
            358.15
        );
        assert_eq!(
            inspect(&root, &[])["sections"][0]["axis"]["logarithmic"],
            log
        );
    }
}

#[test]
fn damaged_unselected_tasks_and_ambiguous_requests_never_replace_prior_results() {
    let root = test_dir("study-invalid");
    let doc = generate(&root, 3, tasks(), "");
    let source = root.join("retained.json");
    let dest = root.join("prior.csv");
    fs::write(&dest, "previous").unwrap();
    let base = ["convert", "retained.json", "prior.csv", "--to", "csv"];
    let reject = |extra: &[&str]| {
        let out = invoke(&root, &[&base[..], extra].concat());
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "previous");
        stderr_document(&out)
    };
    reject(&[]);
    reject(&["--section", "BIAS"]);
    reject(&["--section", "response", "--variables", "V(not_recorded)"]);
    let alias = invoke(
        &root,
        &[
            "convert",
            "retained.json",
            "./retained.json",
            "--to",
            "csv",
            "--section",
            "bias",
        ],
    );
    assert!(!alias.status.success());
    assert_eq!(read_json(&source), doc);
    for (field, bad) in [
        ("/schema_version", json!(2)),
        ("/study/schema_version", json!(4)),
        ("/study/tasks/0/analysis/Ac/start_freq", json!(0.01)),
        (
            "/preparation/tasks/3/noise_temperature_kelvin",
            json!(301.15),
        ),
        ("/task_outcomes/1/id", json!("fake")),
        ("/task_outcomes/1/status", json!("skipped")),
        (
            "/preparation/tasks/1/configuration_digest",
            doc["preparation"]["tasks"][0]["configuration_digest"].clone(),
        ),
        ("/results/runs/0/analyses/1/waveforms/0/x/0", json!(0.0)),
        (
            "/results/runs/0/analyses/1/waveforms/0/complex/real/0",
            json!(2.0),
        ),
    ] {
        let mut changed = doc.clone();
        *changed.pointer_mut(field).unwrap() = bad;
        fs::write(&source, changed.to_string()).unwrap();
        reject(&["--section", "bias"]);
    }
    fs::write(&source, doc.to_string()).unwrap();
    fs::write(
        root.join("config.toml"),
        "[resources]\nmax_external_data_values=40\n",
    )
    .unwrap();
    let e = reject(&["--section", "bias"]);
    assert_eq!(e["error"]["limit"], 40, "{e}");
}

#[test]
fn no_implicit_selection_or_flattening_of_bidirectional_sweeps() {
    let root = test_dir("study-retraced");
    let mut tasks = tasks();
    tasks[2]["analysis"]["DcSweep"]["hysteresis"] = json!(true);
    generate(&root, 3, tasks, "");
    let index = inspect(&root, &["--section", "1"]);
    assert_eq!(index["sections"][0]["fidelity"], "native_only");
    let result = invoke(
        &root,
        &[
            "convert",
            "retained.json",
            "out.csv",
            "--section",
            "1",
            "--to",
            "csv",
        ],
    );
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(stderr_document(&result)["error"]["category"], "conversion");
    assert!(!root.join("out.csv").exists());
    passed(&invoke(
        &root,
        &[
            "convert",
            "retained.json",
            "out.csv",
            "--section",
            "bias",
            "--to",
            "csv",
        ],
    ));
}

#[test]
fn failed_checks_keep_real_rows_but_a_skipped_task_has_no_table() {
    let root = test_dir("study-failed");
    let doc = generate(
        &root,
        3,
        json!([
            {"id":"waveform","analysis":{"Transient":{
                "step_time":1e-5,"stop_time":1e-3,"start_time":0.0,"max_timestep":1e-5,"uic":false
            }}},
            {"id":"blocked","depends_on":["waveform"],"analysis":"DcOp"}
        ]),
        ".meas tran peak MAX V(out) GOAL=2 TOL=0.01",
    );
    let index = inspect(&root, &[]);
    let s = &index["sections"][0];
    assert_eq!(s["status"], "failed");
    assert_eq!(s["reason"], doc["task_outcomes"][0]["reason"]);
    assert_eq!(s["axis"]["unit"], "s");
    assert_eq!(index["sections"][1]["status"], "skipped");
    let convert = |task: &str| {
        invoke(
            &root,
            &[
                "convert",
                "retained.json",
                "out.csv",
                "--to",
                "csv",
                "--section",
                task,
                "--variables",
                "V(out)",
            ],
        )
    };
    assert!(!convert("blocked").status.success());
    assert!(!root.join("out.csv").exists());
    let out = convert("waveform");
    passed(&out);
    assert!(String::from_utf8_lossy(&out.stderr).contains("failed verification"));
    let (_, data) = read_numeric_csv(&root.join("out.csv"));
    assert_eq!(s["rows"], data.len());
    assert!(data.len() > 50 && data.iter().all(|r| (r[1].unwrap() - 0.5).abs() < 1e-9));
}
