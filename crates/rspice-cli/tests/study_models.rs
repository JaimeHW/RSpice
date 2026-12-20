mod common;

use common::{TestDirectory, passed, read_json, test_dir};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn fixture() -> (TestDirectory, Value) {
    let dir = test_dir("study-models");
    fs::create_dir(dir.join("circuits")).unwrap();
    fs::write(
        dir.join("circuits/load.va"),
        concat!(
            "`include \"values.vh\"\n",
            "module spare(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\n",
            "module Load(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n)/`R; endmodule\n",
        ),
    )
    .unwrap();
    fs::write(dir.join("circuits/values.vh"), "`include \"value.vh\"\n").unwrap();
    fs::write(dir.join("circuits/value.vh"), "`define R 1000.0\n").unwrap();
    fs::write(
        dir.join("circuits/source.cir"),
        "Study model\nV1 in 0 1\nR1 in out 1k\nXload out 0 sink\n.end\n",
    )
    .unwrap();
    let study = json!({
        "schema_version": 3, "id":"54dac9d3-e7c4-46d3-b2ae-9db058426b19",
        "circuit": {"path":"circuits/source.cir", "models":[
            {"path":"load.va", "module":"Load", "alias":"sink"}
        ]},
        "tasks":[{"id":"bias","analysis":"DcOp"}],
    });
    (dir, study)
}

fn invoke(dir: &Path, study: &Value, stage: &str, extra: &[&str]) -> Output {
    fs::write(dir.join("study.json"), study.to_string()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args([
            "--isolated",
            "--error-format",
            "json",
            "study",
            stage,
            "study.json",
            "--json",
        ])
        .args(extra)
        .output()
        .unwrap()
}

fn refuses(output: &Output, code: i32, reason: &str) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    let diagnostic: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(diagnostic["error"]["exit_code"], code);
    assert!(diagnostic.to_string().contains(reason), "{diagnostic}");
}

#[test]
fn compiles_named_modules_and_retains_binding_provenance_for_the_executed_device() {
    let (dir, study) = fixture();
    let mut previous = None;
    for (ohms, expected) in [(1000, 0.5_f64), (3000, 0.75)] {
        fs::write(
            dir.join("circuits/value.vh"),
            format!("`define R {ohms}.0\n"),
        )
        .unwrap();
        let output = invoke(&dir, &study, "plan", &[]);
        passed(&output);
        let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
        let bindings = &plan["models"]["bindings"];
        assert_eq!(bindings[0]["module"], "Load");
        assert_eq!(bindings[0]["alias"], "sink");
        let sources = plan["models"]["sources"].as_array().unwrap();
        for name in ["load.va", "values.vh", "value.vh"] {
            assert!(
                sources
                    .iter()
                    .any(|s| s["path"].as_str().unwrap().ends_with(name)
                        && s["sha256"].as_str().unwrap().len() == 64),
                "{sources:?}"
            );
        }
        if let Some(previous) = previous {
            assert_ne!(bindings[0]["source_digest"], previous);
        }
        previous = Some(bindings[0]["source_digest"].clone());
        passed(&invoke(&dir, &study, "run", &["-o", "result.json"]));
        let artifact = read_json(&dir.join("result.json"));
        assert_eq!(artifact["preparation"]["models"], plan["models"]);
        assert_eq!(
            artifact["preparation"]["snapshot_digest"],
            plan["snapshot_digest"]
        );
        let retained: rspice_formats::project_results::ProjectSimulationResults =
            serde_json::from_value(artifact["results"].clone()).unwrap();
        retained.validate().unwrap();
        let restored = retained
            .restore_with(rspice_formats::project_results::ProjectAnalysisResult::into_analysis)
            .unwrap();
        let output_voltage = restored.runs[0].analyses[0]
            .dc_op
            .as_ref()
            .unwrap()
            .node_voltages
            .iter()
            .find(|node| node.name.eq_ignore_ascii_case("V(out)"))
            .unwrap();
        assert!(
            (output_voltage.value - expected).abs() < 1e-12,
            "{output_voltage:?}"
        );
    }
}

#[test]
fn protects_model_and_header_paths_and_enforces_isolation_through_the_closure() {
    let (dir, mut study) = fixture();
    for path in [
        "circuits/load.va",
        "circuits/values.vh",
        "circuits/value.vh",
    ] {
        let before = fs::read(dir.join(path)).unwrap();
        refuses(
            &invoke(&dir, &study, "run", &["-o", path]),
            2,
            "overwrite source",
        );
        assert_eq!(fs::read(dir.join(path)).unwrap(), before);
    }
    fs::rename(dir.join("circuits/value.vh"), dir.join("value.vh")).unwrap();
    refuses(&invoke(&dir, &study, "check", &[]), 65, "value.vh");
    study["circuit"]["include_search_paths"] = json!([".."]);
    passed(&invoke(&dir, &study, "check", &[]));
    fs::rename(dir.join("circuits/load.va"), dir.join("load.va")).unwrap();
    study["circuit"]["include_search_paths"] = json!([]);
    refuses(&invoke(&dir, &study, "plan", &[]), 65, "load.va");
    study["circuit"]["include_search_paths"] = json!(["..", "."]);
    passed(&invoke(&dir, &study, "plan", &[]));
}

#[test]
fn invalid_model_requests_never_publish_results_or_fall_back_to_another_module() {
    let (dir, mut study) = fixture();
    fs::write(dir.join("result.json"), b"previous").unwrap();
    let original = study["circuit"]["models"][0].clone();
    for (key, name, reason) in [
        ("module", "load", "load"),
        ("alias", "sink hack", "alias"),
        ("path", "load.va\n.end", "path"),
    ] {
        study["circuit"]["models"][0] = original.clone();
        study["circuit"]["models"][0][key] = json!(name);
        refuses(
            &invoke(&dir, &study, "run", &["-o", "result.json"]),
            65,
            reason,
        );
    }
    study["circuit"]["models"] =
        json!([original, {"path":"load.va","module":"spare","alias":"SINK"}]);
    refuses(
        &invoke(&dir, &study, "run", &["-o", "result.json"]),
        65,
        "Duplicate",
    );
    assert_eq!(fs::read(dir.join("result.json")).unwrap(), b"previous");
}

#[test]
fn configured_header_roots_and_dependency_limits_apply_to_the_model_closure() {
    let (dir, study) = fixture();
    fs::create_dir(dir.join("settings")).unwrap();
    fs::rename(dir.join("circuits/value.vh"), dir.join("settings/value.vh")).unwrap();
    let check = |limit| {
        fs::write(dir.join("settings/explicit.toml"),
            format!("[paths]\nveriloga_includes=[\".\"]\n[resources]\nmax_dependency_source_bytes={limit}\n")).unwrap();
        invoke(
            &dir,
            &study,
            "plan",
            &["--config", "settings/explicit.toml"],
        )
    };
    let output = check(4096);
    passed(&output);
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    let size = plan["models"]["dependency_bytes"].as_u64().unwrap();
    passed(&check(size));
    for limit in [1, size - 1] {
        let output = check(limit);
        refuses(&output, 75, "dependency_source_bytes");
        let diagnostic: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(diagnostic["error"]["limit"], limit);
    }
}

#[test]
fn rejects_header_depth_and_macro_expansion_over_budget_before_compilation() {
    let (dir, study) = fixture();
    for (setting, limit, resource) in [
        ("max_include_depth", 1, "include_depth"),
        ("max_expanded_source_bytes", 2048, "expanded_source_bytes"),
    ] {
        if setting == "max_expanded_source_bytes" {
            let expanded = "0.0+".repeat(100);
            fs::write(
                dir.join("circuits/value.vh"),
                format!(
                    "`define PART {expanded}0.0\n`define R ({}1000.0)\n",
                    "`PART+".repeat(8)
                ),
            )
            .unwrap();
        }
        fs::write(
            dir.join("policy.toml"),
            format!("[resources]\n{setting}={limit}\n"),
        )
        .unwrap();
        let refused = invoke(&dir, &study, "check", &["--config", "policy.toml"]);
        refuses(&refused, 75, resource);
        let diagnostic: Value = serde_json::from_slice(&refused.stderr).unwrap();
        assert_eq!(diagnostic["error"]["limit"], limit);
    }
}
