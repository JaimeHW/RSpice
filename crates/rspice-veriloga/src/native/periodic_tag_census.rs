//! Every operator derivative a periodic frame carries passes its column.
//!
//! Both plan routes tag each carried derivative as they lower it, and a plan
//! records any it finds untagged
//! ([`untagged_carried_derivative`](crate::jit::model_plan::NativeModelPlan::untagged_carried_derivative)),
//! which refuses only an analysis that installs a frame. These walk the
//! models RSpice ships and the Verilog-A test models in the repository, and
//! refuse a recorded defect and a CFG plan handed to the postfix plan for a
//! missing column: either is a compiler defect.

use std::path::{Path, PathBuf};

use crate::canonical_ir::CanonicalIrArtifact;
use crate::codegen::CompiledModel;
use crate::jit::cfg_plan_builder::build_default_model_plan_reported;
use crate::jit::cfg_program::UNTAGGED_PERIODIC_DERIVATIVE;
use crate::{CompilerOptions, VerilogACompiler};

/// What the census found for one module.
enum Census {
    Tagged { route: &'static str, sites: usize },
    Uncompiled(String),
    Defect(String),
}

fn census(model: &CompiledModel, artifact: &CanonicalIrArtifact) -> Census {
    let (plan, refused) = match build_default_model_plan_reported(model, artifact) {
        Ok(built) => built,
        Err(error) => return Census::Uncompiled(format!("no plan: {error}")),
    };
    if let Some(defect) = plan.periodic_frame_defect {
        return Census::Defect(format!(
            "{:?} derivative at state slot {} has no periodic column",
            defect.operator, defect.slot
        ));
    }
    if let Some(refused) = refused
        .as_ref()
        .filter(|refused| refused.detail.contains(UNTAGGED_PERIODIC_DERIVATIVE))
    {
        return Census::Defect(format!(
            "the CFG route handed it to the postfix plan: {}",
            refused.detail
        ));
    }
    Census::Tagged {
        route: if refused.is_some() { "postfix" } else { "cfg" },
        sites: crate::device::VerilogADevice::periodic_operator_sites_of(model).len(),
    }
}

/// Print each module's result and refuse any defect.
fn report(results: Vec<(String, Census)>) {
    let mut defects = Vec::new();
    let (mut tagged, mut framed, mut uncompiled) = (0, 0, 0);
    for (name, result) in results {
        match result {
            Census::Tagged { route, sites } => {
                tagged += 1;
                framed += usize::from(sites > 0);
                eprintln!("periodic-tags module={name} route={route} sites={sites}");
            }
            Census::Uncompiled(reason) => {
                uncompiled += 1;
                let reason = reason.lines().next().unwrap_or_default().to_owned();
                eprintln!("periodic-tags module={name} uncompiled: {reason}");
            }
            Census::Defect(defect) => {
                eprintln!("periodic-tags module={name} DEFECT: {defect}");
                defects.push(format!("{name}: {defect}"));
            }
        }
    }
    eprintln!(
        "periodic-tags tagged={tagged} with_sites={framed} uncompiled={uncompiled} defects={}",
        defects.len()
    );
    assert!(
        defects.is_empty(),
        "carried operator derivatives without their periodic column:\n{}",
        defects.join("\n")
    );
}

fn verilog_a_sources(directory: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !matches!(name.as_ref(), "target" | "node_modules") && !name.starts_with('.') {
                verilog_a_sources(&path, found);
            }
        } else if name.ends_with(".va") || name.ends_with(".vams") {
            found.push(path);
        }
    }
}

/// The analog modules `source` declares, by name.
fn module_names(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let rest = line
                .strip_prefix("macromodule")
                .or_else(|| line.strip_prefix("module"))?;
            if !rest.starts_with(char::is_whitespace) {
                return None;
            }
            let name: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
                .collect();
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

#[test]
fn every_repository_verilog_a_test_model_tags_its_carried_derivatives() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut sources = Vec::new();
    verilog_a_sources(&root.join("crates"), &mut sources);
    verilog_a_sources(&root.join("tests"), &mut sources);
    sources.sort();
    assert!(
        !sources.is_empty(),
        "no Verilog-A source under crates/ or tests/"
    );
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let mut results = Vec::new();
    for path in &sources {
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .display()
            .to_string();
        for module in module_names(&source) {
            let name = format!("{relative}::{module}");
            let result = match compiler.compile_runtime(&source, Some(&module)) {
                Ok(report) => census(&report.model, &report.canonical_ir),
                Err(error) => Census::Uncompiled(format!("{error:?}")),
            };
            results.push((name, result));
        }
    }
    report(results);
}

#[test]
#[ignore = "release qualification; run with --release --features native -- --ignored --nocapture"]
fn every_shipped_model_tags_its_carried_derivatives() {
    let results = super::census_models::shipped_census_models()
        .map(|shipped| {
            let result = census(&shipped.model, &shipped.canonical_ir);
            (shipped.name, result)
        })
        .collect();
    report(results);
}
