//! Build-specific command discovery without executing a circuit.
//!
//! Execution routes and result mappings are different contracts. In particular,
//! a named core analysis need not have a CLI handler, and a mapped JSON result
//! does not imply that a flat file can retain all its evidence.

use crate::cli::{CapabilitiesArgs, CliError, InputFormat, OutputFormat};
use clap::{CommandFactory, ValueEnum};
use rspice_core::device::veriloga_builtins::generated_veriloga_model_descriptors;
use rspice_core::engine::ControlCircuit;
use rspice_core::execution::{
    ANALYSIS_CAPABILITY_MATRIX, ANALYSIS_RESULT_DOCUMENT_SCHEMA, ANALYSIS_RESULT_DOCUMENT_VERSION,
    AnalysisKind, MappingStatus, analysis_result_kind,
};
use rspice_simulation::study_document::STUDY_SCHEMA_VERSION;
use serde_json::{Value, json};

#[cfg(test)]
mod readme_gaps;

const SCOPE: &str = "Frontend routes and representations in this build; individual circuits still require admission. This report is not numerical or platform qualification.";

pub fn execute(args: CapabilitiesArgs, quiet: bool) -> Result<(), CliError> {
    if args.json {
        return crate::console::line(format_args!("{}", report()));
    }
    if quiet {
        return Ok(());
    }
    crate::console::line(format_args!("RSpice CLI capabilities"))?;
    crate::console::line(format_args!("{}", build_summary()))?;
    crate::console::line(format_args!("Commands: {}", commands().join(", ")))?;
    crate::console::line(format_args!("{SCOPE}"))?;
    crate::console::line(format_args!(
        "{:<14} {:<13} {:<13} Result family (typed JSON)",
        "Analysis", "Execution", "Control"
    ))?;
    for kind in AnalysisKind::ALL {
        let execution = execution_support(kind);
        let control = control_support(kind);
        crate::console::line(format_args!(
            "{:<14} {:<13} {:<13} {}",
            kind.tag(),
            execution.status,
            control.status,
            analysis_result_kind(kind).map_or("unavailable", |family| family.tag()),
        ))?;
        if let Some(reason) = execution.reason {
            crate::console::line(format_args!("  {reason}"))?;
        }
        if let Some(reason) = control.reason {
            crate::console::line(format_args!("  Control: {reason}"))?;
        }
    }
    crate::console::line(format_args!("Additional workflows:"))?;
    crate::console::line(format_args!("  study_files: partial — {}", study_support()))?;
    crate::console::line(format_args!("  persistent_campaigns: partial — {CAMPAIGN}"))?;
    crate::console::line(format_args!(
        "  monte_carlo_continuation: partial — {MC_BATCH}"
    ))?;
    crate::console::line(format_args!("  pz-study: partial — {PZ_STUDY}"))?;
    crate::console::line(format_args!("  hdl run: partial — {HDL_RUN}"))?;
    crate::console::line(format_args!("  netlist: partial — {NETLIST}"))?;
    crate::console::line(format_args!("  run --dry-run: supported — {RUN_PLAN}"))?;
    crate::console::line(format_args!(
        "  saved_result_processing: partial — {SAVED_RESULTS}"
    ))?;
    crate::console::line(format_args!(
        "  partial_spectrum_conversion: partial — {FFT_SUBSET}"
    ))?;
    crate::console::line(format_args!(
        "  compare --policy: partial — {COMPARE_POLICY}"
    ))?;
    for (name, reason) in WORKFLOW_GAPS {
        crate::console::line(format_args!("  {name}: unsupported — {reason}"))?;
    }
    crate::console::line(format_args!(
        "Use --json for result mappings, format names, schema versions, and build identity."
    ))
}

const CATALOG: bool = cfg!(feature = "generated-veriloga-catalog");

fn models() -> Vec<&'static str> {
    let mut names: Vec<_> = generated_veriloga_model_descriptors()
        .iter()
        .map(|descriptor| descriptor.model_name)
        .collect();
    names.sort_unstable();
    names
}

pub(crate) fn build_summary() -> String {
    let names = models();
    let state = if CATALOG { "enabled" } else { "disabled" };
    let list = if names.is_empty() {
        "unavailable".to_owned()
    } else {
        names.join(", ")
    };
    format!(
        "generated-veriloga-catalog: {state}\nGenerated Verilog-A models ({}): {list}",
        names.len()
    )
}

fn commands() -> Vec<String> {
    crate::cli::Cli::command()
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .map(|command| command.get_name().to_string())
        .collect()
}

const RUN_PLAN: &str = "Prepares a versioned JSON plan without solving. Use --isolated to skip ambient configuration. Dynamic work is resolved during simulation.";
const COMPARE_POLICY: &str = "Per-probe TOML limits and windows apply to numeric comparisons. Native VCD and typed FFT support JUnit but reject policies. Approval excludes policies and JUnit.";
const NETLIST: &str = "One saved project test, single point, independent tasks and self-contained stimuli. Emits the deck, embedded HDL files and a JSON source map. No simulation or project edits.";
const HDL_RUN: &str = "One digital top, Verilog-2005 keywords and ordered sources. Use run with .hdl for mixed circuits. Use either --vcd or design-authored dump tasks.";

const PZ_STUDY: &str = "Sampled filters require a common clock and a maximum frequency below Nyquist. The delay-pade method is approximate. Its bound applies to the delay operator only.";

#[derive(serde::Serialize)]
struct Support {
    status: &'static str,
    reason: Option<&'static str>,
}

impl Support {
    const fn supported() -> Self {
        Self {
            status: "supported",
            reason: None,
        }
    }

    const fn unsupported(reason: &'static str) -> Self {
        Self {
            status: "unsupported",
            reason: Some(reason),
        }
    }

    const fn partial(reason: &'static str) -> Self {
        Self {
            status: "partial",
            reason: Some(reason),
        }
    }
}

// Deliberately independent of analysis_result_kind: the presence of a schema
// must never turn into a claim that this executable has an execution route.
fn execution_support(kind: AnalysisKind) -> Support {
    match kind {
        AnalysisKind::ImplicitOp
        | AnalysisKind::Op
        | AnalysisKind::Dc
        | AnalysisKind::Ac
        | AnalysisKind::Tran
        | AnalysisKind::Noise
        | AnalysisKind::Sp
        | AnalysisKind::Stb
        | AnalysisKind::Distortion
        | AnalysisKind::PoleZero
        | AnalysisKind::Sensitivity
        | AnalysisKind::TransferFunction
        | AnalysisKind::Pss
        | AnalysisKind::Pac
        | AnalysisKind::Pxf
        | AnalysisKind::Hbxf
        | AnalysisKind::PNoise
        | AnalysisKind::Pstb
        | AnalysisKind::HarmonicBalance
        | AnalysisKind::Envelope
        | AnalysisKind::MonteCarlo
        | AnalysisKind::Fourier
        | AnalysisKind::Fft
        | AnalysisKind::Qpss
        | AnalysisKind::Qpac
        | AnalysisKind::Qpxf
        | AnalysisKind::Qpnoise
        | AnalysisKind::Qpsp
        | AnalysisKind::Psp
        | AnalysisKind::Hbsp
        | AnalysisKind::DcMatch
        | AnalysisKind::AcMatch => Support::supported(),
        AnalysisKind::Optimize | AnalysisKind::HbNoise => Support::partial(
            "Available through typed study run requests and retained study result JSON; declarative run and flat-format adapters are not exposed.",
        ),
    }
}

fn control_support(kind: AnalysisKind) -> Support {
    if ControlCircuit::analysis_command_name(kind).is_some() {
        Support::supported()
    } else if matches!(kind, AnalysisKind::Fourier | AnalysisKind::Fft) {
        Support::partial(
            "Authored post-processing runs with control tran/run; there is no direct command for this analysis.",
        )
    } else {
        Support::unsupported(
            "No direct control-host analysis handler; declarative execution is reported separately.",
        )
    }
}

fn mapping(status: MappingStatus) -> Value {
    json!({
        "status": match status {
            MappingStatus::Mapped => "mapped",
            MappingStatus::Partial(_) => "partial",
            MappingStatus::Unsupported(_) => "unsupported",
        },
        "reason": status.note(),
    })
}

fn study_support() -> String {
    format!(
        "Study check, plan and run accept version {STUDY_SCHEMA_VERSION} typed task graphs. \
         Retained results use version {} and run summaries use version {}. \
         Some advanced routes reject custom execution limits. \
         Structured sweeps, external compiled model binding and saved study result conversion are unavailable. \
         Use rspice run for .STEP, .MC, --monte-carlo or --corners.",
        super::study::RESULT_VERSION,
        super::study::SUMMARY_VERSION
    )
}

const CAMPAIGN: &str = "campaign executes isolated independent SPICE decks from a version 1 TOML manifest with bounded local workers, aggregate JUnit and verified retry. Control scripts, external HDL and deck-directed writes are unsupported.";
const SAVED_RESULTS: &str = "Results inspect lists saved evidence. Transient waveform measurements and derived tables for external plots require a complete verified .rsr store.";

const FFT_SUBSET: &str = "Convert --fft-subset exports selected requests and frequency bins to JSON for inspection. Conversion, comparison and approval require the original complete transform.";

const MC_BATCH: &str = "run --monte-carlo supports indexed batches, checkpoint resume and complete merges for named DC voltages on one independent deck. Authored .MC cards support indexed START batches only.";
const WORKFLOW_GAPS: [(&str, &str); 0] = [];

fn format_names<T: ValueEnum>() -> Vec<String> {
    T::value_variants()
        .iter()
        .filter_map(|value| {
            value
                .to_possible_value()
                .map(|value| value.get_name().to_owned())
        })
        .collect()
}

fn report() -> Value {
    let analyses: Vec<_> = AnalysisKind::ALL
        .into_iter()
        .map(|kind| {
            json!({
                "id": kind.tag(),
                "execution": execution_support(kind),
                "control": control_support(kind),
                "control_command": ControlCircuit::analysis_command_name(kind),
                "result_family": analysis_result_kind(kind).map(|family| family.tag()),
            })
        })
        .collect();
    let result_families: Vec<_> = ANALYSIS_CAPABILITY_MATRIX
        .iter()
        .map(|row| {
            json!({
                "id": row.result.tag(),
                "scalar": mapping(row.cli.scalar),
                "step": mapping(row.cli.stepped),
                "temperature": mapping(row.cli.temperature),
            })
        })
        .collect();
    let mut workflows: Vec<_> = WORKFLOW_GAPS
        .iter()
        .map(|(id, reason)| {
            json!({
                "id": id,
                "support": Support::unsupported(reason),
            })
        })
        .collect();
    workflows.insert(
        0,
        json!({ "id": "study_files", "support": { "status": "partial", "reason": study_support() } }),
    );
    workflows.push(json!({
        "id":"persistent_campaigns",
        "support":{"status":"partial","reason":CAMPAIGN},
        "summary":{"schema":"rspice.campaign","schema_version":1}
    }));
    workflows.push(json!({
        "id":"monte_carlo_continuation",
        "support":Support::partial(MC_BATCH)
    }));
    workflows.push(json!({
        "id": "pz-study",
        "support": Support::partial(PZ_STUDY),
        "methods": {
            "sampled": { "status": "supported", "domain": "z", "scope": "single-rate filters below Nyquist" },
            "delay-pade": { "status": "approximate", "domain": "s", "scope": "first-order Padé, error bound on each delay operator" },
        },
    }));
    workflows.push(json!({
        "id":"hdl run",
        "support":Support::partial(HDL_RUN),
        "summary":{"schema":"rspice.hdl.summary","schema_version":1},
        "reports":["junit","tap"],
        "trace":"vcd",
    }));
    workflows.push(json!({
        "id":"netlist",
        "support":Support::partial(NETLIST),
        "summary":{"schema":"rspice.project.netlist","schema_version":1},
    }));
    workflows.push(json!({
        "id": "run --dry-run",
        "support": Support::supported(),
        "scope": RUN_PLAN,
        "summary": {"schema": "rspice.run.plan", "schema_version": 1},
        "isolation": "--isolated",
    }));
    workflows.push(json!({
        "id": "compare --policy",
        "support": Support::partial(COMPARE_POLICY),
        "policy": {"format": "toml", "schema_version": 1},
        "reports": ["junit"],
    }));
    workflows.push(json!({
        "id": "saved_result_processing",
        "support": Support::partial(SAVED_RESULTS),
        "commands": ["results inspect", "results measure", "results derive"],
        "schema_version": 1,
        "derived_tables": ["csv", "tsv", "json"],
    }));
    workflows.push(json!({
        "id": "partial_spectrum_conversion",
        "support": Support::partial(FFT_SUBSET),
        "output": {"format":"json","schema":"rspice.fft.subset","schema_version":1},
    }));
    let models = models();
    json!({
        "schema": "rspice.capabilities",
        "schema_version": 1,
        "run_id": crate::observability::run_id(),
        "tool": super::health::tool_identity(),
        "commands": commands(),
        "generated_veriloga_catalog": CATALOG,
        "generated_veriloga_models": {
            "status": if models.is_empty() { "unavailable" } else { "supported" },
            "names": models,
        },
        "study": {
            "input_version": STUDY_SCHEMA_VERSION,
            "result_version": super::study::RESULT_VERSION,
            "summary_version": super::study::SUMMARY_VERSION,
        },
        "scope": SCOPE,
        "analyses": analyses,
        "result_document": {
            "schema": ANALYSIS_RESULT_DOCUMENT_SCHEMA,
            "schema_version": ANALYSIS_RESULT_DOCUMENT_VERSION,
            "format": "json",
            "families": result_families,
        },
        "formats": {
            "input": format_names::<InputFormat>(),
            "output": format_names::<OutputFormat>(),
            "scope": "Command-level format names; result-specific representability is checked before export. Flat projections may omit typed evidence.",
        },
        "workflows": workflows,
    })
}
