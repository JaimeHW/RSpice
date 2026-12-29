//! Read a self-contained study artifact, never its original deck or model paths.
//! Validate the entire graph and native result history before selecting a task.
use super::{CliError, ExportTable, conversion_error, json};
use crate::commands::study::{RESULT_VERSION, verification_failure};
use rspice_core::ResourceLimits;
use rspice_formats::project_results::ProjectSimulationResults;
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_simulation::execution_identity::{analysis_config_digest, canonical_analysis_kind};
use rspice_simulation::study_document::{AnalysisSpec, StudyDocument, StudyDocumentError};
use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, SimulationPlanId};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

mod projection;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    schema: String,
    schema_version: u32,
    run_id: String,
    #[serde(rename = "tool")]
    _tool: serde::de::IgnoredAny,
    study: StudyDocument,
    preparation: Preparation,
    results: ProjectSimulationResults,
    success: bool,
    task_outcomes: Vec<Outcome>,
    executed_netlists: HashMap<String, String>,
}

#[derive(Deserialize)]
struct Preparation {
    valid: bool,
    study_id: SimulationPlanId,
    study_schema_version: u32,
    snapshot_digest: ContentDigest,
    source_digest: ContentDigest,
    task_count: usize,
    tasks: Vec<Prepared>,
}

#[derive(Deserialize)]
struct Prepared {
    id: String,
    instance_id: AnalysisInstanceId,
    label: String,
    depends_on: Vec<String>,
    dependency_ids: Vec<AnalysisInstanceId>,
    analysis_tag: u8,
    configuration_digest: ContentDigest,
    noise_temperature_kelvin: Option<f64>,
    analysis: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    id: String,
    instance_id: AnalysisInstanceId,
    status: String,
    success: bool,
    reason: Option<String>,
}

pub(in crate::commands) struct Task {
    pub(in crate::commands) id: String,
    pub(in crate::commands) instance_id: AnalysisInstanceId,
    pub(in crate::commands) status: String,
    pub(in crate::commands) reason: Option<String>,
    pub(in crate::commands) analysis: AnalysisResult,
    logarithmic: bool,
    has_parameter_axis: bool,
}

pub(in crate::commands) fn read(
    path: &Path,
    text: &str,
    limits: ResourceLimits,
) -> Result<Vec<Task>, CliError> {
    json::admit_study(path, text, limits)?;
    let doc: Artifact = serde_json::from_str(text).map_err(|e| conversion_error(path, e))?;
    let fail = |message: &str| conversion_error(path, format!("invalid study results: {message}"));
    if doc.schema != "rspice.study.results" || doc.schema_version != RESULT_VERSION {
        return Err(fail("unsupported rspice.study.results version"));
    }
    let report = doc.preparation;
    if !report.valid
        || doc.run_id.is_empty()
        || report.study_id != doc.study.id
        || report.study_schema_version != doc.study.schema_version
    {
        return Err(fail("preparation does not identify this study"));
    }
    // Lowering binds each case-sensitive authored ID to the study UUID. No
    // preparation, elaboration, external reads or solver invocation is needed.
    let requests = doc
        .study
        .lower_tasks(limits, &crate::abort::ProcessAbort)
        .map_err(|e| match e {
            StudyDocumentError::ResourceLimit(source) => CliError::ResourceLimit {
                path: path.into(),
                source,
            },
            StudyDocumentError::Aborted => CliError::Interrupted,
            e => conversion_error(path, e),
        })?;
    let mut named: HashMap<_, _> = requests
        .into_iter()
        .zip(&doc.study.tasks)
        .map(|(request, task)| (request.instance_id, (request, task)))
        .collect();

    // Reuse native validation, including every analysis and dataset digest.
    let restored = doc
        .results
        .restore_with(|a| a.into_analysis())
        .map_err(|e| conversion_error(path, e))?;
    let mut runs = restored.runs;
    if runs.len() != 1 {
        return Err(fail("expected one retained run"));
    }
    let run = runs.pop().unwrap();
    let receipt = run
        .prepared_receipt()
        .ok_or_else(|| fail("missing prepared receipt"))?;
    let n = named.len();
    if receipt.prepared_snapshot_digest() != report.snapshot_digest
        || receipt.source_content_digest() != report.source_digest
        || report.task_count != n
        || report.tasks.len() != n
        || receipt.tasks().len() != n
        || doc.task_outcomes.len() != n
        || run.analyses.len() != n
        || doc.success != run.success
        || doc.success != doc.task_outcomes.iter().all(|o| o.success)
    {
        return Err(fail("run, preparation and outcomes disagree"));
    }
    let mut blocked = HashMap::new();
    let mut netlists = doc.executed_netlists;
    for (i, sealed) in receipt.tasks().iter().enumerate() {
        let id = sealed.instance_id();
        let Some((mut request, task)) = named.remove(&id) else {
            return Err(fail("unknown or repeated task identity"));
        };
        let q = &mut request.analysis;
        let prepared = &report.tasks[i];
        let outcome = &doc.task_outcomes[i];
        let result = &run.analyses[i];
        // Noise runs at the circuit temperature, even when the authored spec
        // named another value. Rebuild the sealed input without opening the deck.
        if let Some(kelvin) = prepared.noise_temperature_kelvin {
            let AnalysisSpec::Noise { temperature, .. } = &mut q.spec else {
                return Err(fail("noise temperature on a non-noise task"));
            };
            *temperature = kelvin;
        }
        if outcome.id != task.id
            || outcome.instance_id != id
            || prepared.id != task.id
            || prepared.instance_id != id
            || prepared.label != request.label
            || prepared.depends_on != task.depends_on
            || prepared.analysis != serde_json::json!(task.analysis)
            || prepared.analysis_tag != sealed.analysis_kind_tag()
            || prepared.configuration_digest != sealed.config_digest()
            || prepared.dependency_ids != sealed.dependencies()
            || request.dependencies != sealed.dependencies()
            || canonical_analysis_kind(&q.spec) != sealed.canonical_kind()
            || result
                .provenance
                .as_ref()
                .is_none_or(|p| p.source_instance_id() != id)
        {
            return Err(fail(&format!(
                "inconsistent task identity or settings for '{}'",
                task.id
            )));
        }
        // The engine binds operating points to the run temperature, and
        // transient producers can acquire observation cards and checkpoint
        // state. Their sealed digest is the prepared one checked above.
        // For unchanged sweep configurations also bind the original settings
        // (including the logarithmic scale we will export) to that digest.
        if matches!(
            result.analysis_type,
            AnalysisType::Ac | AnalysisType::Noise | AnalysisType::DcSweep
        ) && analysis_config_digest(
            &q.analysis_line,
            &q.spec,
            q.config.as_ref(),
            &q.spec_options,
            q.numeric_override.as_ref(),
        ) != sealed.config_digest()
        {
            return Err(fail(&format!(
                "configuration digest mismatch for '{}'",
                task.id
            )));
        }
        let dependency = sealed
            .dependencies()
            .iter()
            .find_map(|dep| blocked.get(dep));
        let (status, reason) = if let Some(parent) = dependency {
            (
                "skipped",
                Some(format!("prerequisite task {parent} did not pass")),
            )
        } else if let Some(reason) = verification_failure(result) {
            ("failed", Some(reason))
        } else {
            ("passed", None)
        };
        if outcome.status != status
            || outcome.reason != reason
            || outcome.success != (status == "passed")
            || result.success != dependency.is_none()
            || (result.success
                && netlists
                    .remove(&id.to_string())
                    .is_none_or(|text| text.is_empty()))
        {
            return Err(fail(&format!(
                "outcome or executed netlist disagrees for '{}'",
                task.id
            )));
        }
        if !outcome.success {
            blocked.insert(id, task.id.as_str());
        }
    }
    if !netlists.is_empty() {
        return Err(fail("unexpected executed netlist"));
    }
    Ok(doc
        .task_outcomes
        .into_iter()
        .zip(run.analyses)
        .zip(report.tasks)
        .map(|((o, analysis), prepared)| Task {
            id: o.id,
            instance_id: o.instance_id,
            status: o.status,
            reason: o.reason,
            analysis,
            has_parameter_axis: prepared.analysis.get("AcData").is_some()
                || prepared.analysis["Noise"]["parameter_columns"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty()),
            logarithmic: ["Ac", "Noise"].into_iter().any(|kind| {
                // AC serializes its sweep in title case and noise in lowercase.
                prepared.analysis[kind]["sweep"]
                    .as_str()
                    .is_some_and(|sweep| {
                        sweep.eq_ignore_ascii_case("decade") || sweep.eq_ignore_ascii_case("octave")
                    })
            }),
        })
        .collect())
}

/// Study IDs may consist entirely of digits, so never treat them as indices.
pub(in crate::commands) fn select(
    path: &Path,
    tasks: &[Task],
    selector: Option<&str>,
) -> Result<usize, CliError> {
    match selector {
        None if tasks.len() == 1 => Ok(0),
        Some(id) => tasks.iter().position(|t| t.id == id).ok_or_else(|| {
            conversion_error(
                path,
                format!("no retained task '{id}'; --section requires an exact study task ID"),
            )
        }),
        None => Err(conversion_error(
            path,
            "multiple study tasks; use --section TASK_ID after listing them with results inspect",
        )),
    }
}

pub(super) fn export(
    path: &Path,
    text: &str,
    selector: Option<&str>,
    limits: ResourceLimits,
) -> Result<ExportTable, CliError> {
    let tasks = read(path, text, limits)?;
    let index = select(path, &tasks, selector)?;
    let task = &tasks[index];
    let table = task.table(path, limits)?.ok_or_else(|| {
        conversion_error(
            path,
            format!(
                "task '{}' ({}, {}) has no supported sampled table",
                task.id,
                task.analysis.analysis_type.spice_command(),
                task.status
            ),
        )
    })?;
    if task.status == "failed" {
        crate::observability::diagnostic(
            "conversion_note",
            None,
            format_args!(
                "Task '{}' failed verification. Exporting its retained samples only.",
                task.id
            ),
        );
    }
    Ok(table)
}
