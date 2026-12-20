//! Capability discovery must distinguish execution, control, and result fidelity.
mod common;

use serde_json::Value;
use std::process::{Command, Output};

fn invoke(config: &std::path::Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("--config")
        .arg(config)
        .args(arguments)
        .env_remove("RUST_LOG")
        .output()
        .expect("run rspice")
}

fn capabilities(config: &std::path::Path) -> Value {
    let output = invoke(config, &["--quiet", "capabilities", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).expect("single JSON document")
}

fn row<'a>(document: &'a Value, id: &str) -> &'a Value {
    document["analyses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == id)
        .expect("analysis is inventoried")
}

#[test]
fn automation_options_are_discoverable_without_loading_a_deck() {
    let dir = common::test_dir("automation options");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let doc = capabilities(&config);
    let workflows = doc["workflows"].as_array().unwrap();
    let find = |id: &str| workflows.iter().find(|w| w["id"] == id).unwrap();
    let plan = find("run --dry-run");
    assert_eq!(plan["support"]["status"], "supported");
    assert_eq!(plan["isolation"], "--isolated");
    assert_eq!(plan["summary"]["schema"], "rspice.run.plan");
    let policy = find("compare --policy");
    assert_eq!(policy["support"]["status"], "partial");
    assert_eq!(policy["policy"]["schema_version"], 1);
    assert_eq!(policy["reports"][0], "junit");
    let text = String::from_utf8(invoke(&config, &["capabilities"]).stdout).unwrap();
    for (command, option) in [("run", "--dry-run"), ("compare", "--policy")] {
        assert!(text.contains(&format!("{command} {option}")));
        let help = invoke(&config, &[command, "--help"]);
        assert!(help.status.success());
        let help = String::from_utf8(help.stdout).unwrap();
        assert!(
            help.contains(option) && help.contains("--isolated"),
            "{help}"
        );
    }
}

#[test]
fn identity_reports_the_linked_models_and_independent_study_contracts() {
    let dir = common::test_dir("build_identity");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let doc = capabilities(&config);
    assert!(doc["run_id"].as_str().is_some_and(|id| !id.is_empty()));
    let short = invoke(&config, &["--version"]);
    let expected = format!(
        "rspice {} ({}, {} build, commit {})\n",
        env!("CARGO_PKG_VERSION"),
        env!("RSPICE_BUILD_TARGET"),
        env!("RSPICE_BUILD_PROFILE"),
        env!("RSPICE_BUILD_COMMIT")
    );
    assert_eq!(String::from_utf8(short.stdout).unwrap(), expected);
    let verbose = invoke(&config, &["--version", "--verbose"]);
    assert_eq!(
        verbose.stdout,
        invoke(&config, &["--verbose", "--version"]).stdout
    );
    let text = String::from_utf8(verbose.stdout).unwrap();
    assert!(text.starts_with(&expected));
    let feature = cfg!(feature = "generated-veriloga-catalog");
    let state = if feature { "enabled" } else { "disabled" };
    assert_eq!(doc["generated_veriloga_catalog"], feature);
    assert!(text.contains(&format!("generated-veriloga-catalog: {state}")));
    let mut models: Vec<_> =
        rspice_core::device::veriloga_builtins::generated_veriloga_model_descriptors()
            .iter()
            .map(|m| m.model_name)
            .collect();
    models.sort_unstable();
    assert_eq!(
        doc["generated_veriloga_models"]["names"],
        serde_json::json!(models)
    );
    assert!(text.contains(&format!("models ({})", models.len())));
    assert!(models.iter().all(|name| text.contains(name)));
    assert_eq!(
        doc["study"]["input_version"],
        rspice_simulation::study_document::STUDY_SCHEMA_VERSION
    );
    assert_eq!(doc["study"]["input_versions"], serde_json::json!([2, 3]));
    assert_eq!(
        doc["study"]["axes"],
        serde_json::json!(["sweep", "corner", "monte_carlo"])
    );
    assert_eq!(
        doc["study"]["model_bindings"],
        serde_json::json!(["veriloga_source"])
    );
    assert_eq!(
        doc["study"]["export_analyses"],
        serde_json::json!(["op", "dc", "tran", "ac", "noise"])
    );
    assert_eq!(doc["study"]["result_version"], 1);
    assert_eq!(doc["study"]["summary_version"], 1);
    let pz = doc["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == "pz-study")
        .unwrap();
    assert_eq!(pz["methods"]["delay-pade"]["status"], "approximate");
    assert_eq!(pz["methods"]["sampled"]["status"], "supported");
    assert!(
        doc["commands"]
            .as_array()
            .unwrap()
            .contains(&Value::from("pz-study"))
    );
}

#[test]
fn discovery_includes_unexposed_analyses_and_separates_control_support() {
    let dir = common::test_dir("capability-inventory");
    let config = dir.join("config.toml");
    // Discovery performs no parser, model-loading, or solver work.
    std::fs::write(&config, "[resources]\nmax_netlist_bytes = 1\n").unwrap();
    let document = capabilities(&config);
    assert_eq!(document["schema"], "rspice.capabilities");
    assert_eq!(document["schema_version"], 1);
    assert_eq!(document["tool"]["commit"], env!("RSPICE_BUILD_COMMIT"));
    let entries = document["analyses"].as_array().unwrap();
    let ids: std::collections::BTreeSet<_> = entries
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    let expected = rspice_core::execution::AnalysisKind::ALL.map(|kind| kind.tag());
    assert_eq!(entries.len(), expected.len());
    assert_eq!(ids, expected.into_iter().collect());
    for id in ["optimize", "hbnoise"] {
        let entry = row(&document, id);
        assert_eq!(entry["execution"]["status"], "partial");
        assert!(
            entry["execution"]["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty())
        );
        assert!(entry["result_family"].is_null());
    }
    for id in [
        "op", "dc", "ac", "tran", "noise", "stb", "pz", "sens", "tf", "disto",
    ] {
        assert_eq!(row(&document, id)["execution"]["status"], "supported");
        assert_eq!(row(&document, id)["control"]["status"], "supported");
        assert_eq!(row(&document, id)["control_command"], id);
    }
    for id in ["pss", "hb", "pac", "pnoise", "mc", "qpss", "psp", "hbsp"] {
        assert_eq!(row(&document, id)["execution"]["status"], "supported");
        assert_eq!(row(&document, id)["control"]["status"], "unsupported");
    }
    for id in ["four", "fft"] {
        assert_eq!(row(&document, id)["control"]["status"], "partial");
        assert!(row(&document, id)["control_command"].is_null());
    }
}

#[test]
fn discovery_reuses_result_contracts_and_exposes_format_direction() {
    let dir = common::test_dir("capability-formats");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let document = capabilities(&config);
    assert_eq!(
        document["result_document"]["schema"],
        rspice_core::execution::ANALYSIS_RESULT_DOCUMENT_SCHEMA
    );
    assert_eq!(
        document["result_document"]["schema_version"],
        rspice_core::execution::ANALYSIS_RESULT_DOCUMENT_VERSION
    );
    let families = document["result_document"]["families"].as_array().unwrap();
    for id in [
        "port-noise",
        "qpss",
        "qpxf",
        "pstb",
        "dcmatch",
        "monte-carlo",
    ] {
        let family = families.iter().find(|family| family["id"] == id).unwrap();
        for axis in ["scalar", "step", "temperature"] {
            assert_eq!(family[axis]["status"], "mapped");
        }
    }
    assert!(
        document["formats"]["input"]
            .as_array()
            .unwrap()
            .contains(&Value::from("touchstone"))
    );
    assert!(
        !document["formats"]["output"]
            .as_array()
            .unwrap()
            .contains(&Value::from("touchstone"))
    );
    assert!(
        document["formats"]["scope"]
            .as_str()
            .unwrap()
            .contains("representability")
    );
}

#[test]
fn declared_limitations_agree_with_command_admission() {
    let dir = common::test_dir("capability-admission");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let deck = dir.join("control.cir");
    std::fs::write(
        &deck,
        "Control capability\nV1 out 0 1\nR1 out 0 1k\n.control\npss 1k\n.endc\n.end\n",
    )
    .unwrap();
    let output = invoke(
        &config,
        &["--quiet", "check", deck.to_str().unwrap(), "--json"],
    );
    assert!(!output.status.success(), "{output:?}");
    let checked: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(checked["valid"], false);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("no electrical or presentation handler")
    );
}

#[test]
fn capability_help_text_and_quiet_modes_are_discoverable() {
    let dir = common::test_dir("capability-console");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    for args in [["--help"].as_slice(), ["completions", "bash"].as_slice()] {
        let output = invoke(&config, args);
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("capabilities"));
    }
    let text = invoke(&config, &["capabilities"]);
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("Execution"));
    assert!(text.contains("Control"));
    assert!(text.contains("optimize"));
    assert!(text.contains("unsupported"));
    assert!(text.contains("hdl run: partial"));
    let doc = capabilities(&config);
    let workflow = doc["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "hdl run")
        .unwrap();
    assert_eq!(workflow["support"]["status"], "partial");
    assert_eq!(workflow["summary"]["schema"], "rspice.hdl.summary");
    let netlist = doc["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "netlist")
        .unwrap();
    assert_eq!(netlist["support"]["status"], "partial");
    assert_eq!(netlist["summary"]["schema"], "rspice.project.netlist");
    let help = invoke(&config, &["netlist", "--help"]);
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    for option in ["--top", "--include", "--output", "--summary"] {
        assert!(text.contains(option), "{option}");
    }
    let help = invoke(&config, &["hdl", "run", "--help"]);
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    for option in [
        "--top",
        "--file-list",
        "--define",
        "--include-dir",
        "--vcd",
        "--seed",
        "--timeout",
        "--end-time",
        "--summary",
        "--report-format",
    ] {
        assert!(help.contains(option), "{option}");
    }
    let quiet = invoke(&config, &["--quiet", "capabilities"]);
    assert!(quiet.status.success());
    assert!(quiet.stdout.is_empty());
}
