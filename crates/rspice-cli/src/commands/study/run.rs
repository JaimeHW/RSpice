use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rspice_core::AbortSignal;
use rspice_formats::project_results::{
    ProjectSimulationResults, ProjectSimulationResultsData, ProjectSimulationRun,
    ProjectWaveformData,
};
use rspice_results::analysis_result::{AnalysisResult, CheckVerdict};
use rspice_results::provenance::AnalysisResultProvenance;
use rspice_results::run::{ExecutionTarget, SimulationRun, SimulationRunLifecycle};
use rspice_results::saved_output::SavedOutputMaterializationStatus;
use rspice_simulation::error::{ResultStorageFailure, SimulationError};
use rspice_simulation::execution::{PreparedRunAuthorization, SavePolicy};
use rspice_simulation::output_contract::materialization::{
    apply_saved_output_policy, materialize_saved_outputs,
};
use rspice_simulation::runner::SimulationRunner;
use serde::Serialize;
use serde_json::{Value, json};

use super::{PreparedPoint, PreparedStudy, check_abort, failure, invalid, prepare};
use crate::cli::{CliError, Config, StudyRunArgs, map_atomic_output_error};
use crate::commands::publish::{self, destinations::Role};

pub(super) fn execute(args: StudyRunArgs, config: &Config, quiet: bool) -> Result<(), CliError> {
    crate::abort::install_interrupt_handler();
    let timeout = args
        .study
        .timeout
        .map(crate::abort::arm_timeout)
        .transpose()?;
    let result = execute_inner(&args, config, quiet);
    drop(timeout);
    match result {
        Ok((mut summary, verification)) => {
            if args.study.json {
                if let Some(error) = &verification {
                    summary["error"] =
                        json!({"message":error.to_string(), "details":error.details()});
                }

                crate::console::line(format_args!(
                    "{}",
                    crate::observability::versioned_envelope(
                        "rspice.study.run",
                        super::SUMMARY_VERSION,
                        summary
                    )
                ))?;
            } else if !quiet {
                let status = if verification.is_some() {
                    "verification failed"
                } else {
                    "completed"
                };
                crate::console::line(format_args!("Study {status}: {}", args.output.display()))?;
            }
            verification.map_or(Ok(()), Err)
        }
        Err(error) => {
            let error = if crate::abort::ProcessAbort.is_aborted() {
                super::super::run::cancellation_cli_error(args.study.timeout)
            } else {
                error
            };
            if args.study.json {
                crate::console::line(format_args!(
                    "{}",
                    crate::observability::versioned_envelope(
                        "rspice.study.run",
                        super::SUMMARY_VERSION,
                        json!({
                            "success": false, "output": args.output,
                            "error": {"message": error.to_string(), "details": error.details()},
                        })
                    )
                ))?;
            }
            Err(error)
        }
    }
}

fn execute_inner(
    args: &StudyRunArgs,
    config: &Config,
    quiet: bool,
) -> Result<(Value, Option<CliError>), CliError> {
    let mut prepared = prepare(&args.study.input, config)?;
    let paths = if prepared.axis.is_some() {
        (0..prepared.points.len())
            .map(|i| point_path(&args.output, i))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![args.output.clone()]
    };
    let mut outputs = paths
        .iter()
        .map(|p| (Role::RESULT, p.as_path()))
        .collect::<Vec<_>>();
    if prepared.axis.is_some() {
        outputs.push((Role::RESULT, &args.output));
    }
    let (destinations, _scope) = publish::destinations::begin(&outputs, &[])?;
    for source in [prepared.path.as_path(), prepared.circuit_path.as_path()]
        .into_iter()
        .chain(prepared.models.paths())
    {
        destinations.protect_inputs(config, source)?;
    }
    for point in &prepared.points {
        check_abort(args.study.timeout)?;
        for dependency in point.snapshot.sealed_source_dependencies() {
            destinations.protect(dependency.resolved_path())?;
            destinations.protect(dependency.owner_path())?;
        }
        for data_file in point.snapshot.metadata().sealed_data_files {
            destinations.protect(&data_file)?;
        }
    }
    let storage_limit = prepared
        .points
        .first()
        .and_then(|point| point.snapshot.save_policy().maximum_storage_bytes());
    if prepared.axis.is_some() {
        // Turn on the transaction's streaming hashes after source discovery.
        destinations.record_digests();
    }
    let transaction = publish::begin()?;
    let started = Instant::now();
    let mut used = 0u64;
    let mut summaries = Vec::with_capacity(paths.len());
    let mut verification = None;
    let points = std::mem::take(&mut prepared.points);
    for (index, (path, point)) in paths.iter().zip(points).enumerate() {
        let coordinate_index = prepared.axis.as_ref().map(|_| index);
        let host = PointHost {
            args,
            quiet,
            prepared: &prepared,
            path,
            index: coordinate_index,
        };
        let outcome = run_point(host, point, &mut used)?;
        if let Some(error) = outcome.verification {
            verification.get_or_insert(error);
        }
        summaries.push(outcome.summary);
    }
    let summary = if let Some(axis) = &prepared.axis {
        let hashes = destinations.published_digests(&paths);
        if hashes.len() != paths.len() || summaries.len() != paths.len() {
            return Err(internal(
                "Study point count or staged file digests do not match the plan".into(),
            ));
        }
        for (point, hash) in summaries.iter_mut().zip(hashes) {
            point["sha256"] = hash["sha256"].clone();
        }
        let mut summary = json!({
            "success":verification.is_none(), "study_id":prepared.document.id,
            "axis":axis, "point_count":summaries.len(),
            "task_count":summaries.len().saturating_mul(prepared.document.tasks.len()),
            "execution_limits":config.resources.limits(),
            "elapsed_seconds":started.elapsed().as_secs_f64(),
            "tool":super::super::health::tool_identity(),
        });
        summary["points"] = Value::Array(summaries);
        let mut manifest = crate::observability::versioned_envelope(
            "rspice.study.index",
            super::INDEX_VERSION,
            summary,
        );
        publish::set_manifest(&args.output, |output| {
            write_artifact(
                output,
                &manifest,
                storage_limit,
                &args.output,
                args.study.timeout,
                &mut used,
            )
        })
        .map_err(|error| map_atomic_output_error(&args.output, error))?;
        let fields = manifest.as_object_mut().expect("index object");
        for key in ["schema", "schema_version", "run_id"] {
            fields.remove(key);
        }
        manifest["output"] = json!(args.output);
        manifest
    } else {
        summaries
            .pop()
            .ok_or_else(|| internal("No study result was staged".into()))?
    };
    check_abort(args.study.timeout)?;
    transaction.commit()?;
    Ok((summary, verification))
}

fn point_path(index: &Path, position: usize) -> Result<PathBuf, CliError> {
    let name =
        index
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| CliError::InvalidArgument {
                message: "A study index requires a UTF-8 file name".into(),
                suggestion: None,
            })?;
    Ok(index.with_file_name(format!("{name}.point-{:06}.json", position + 1)))
}

struct PointOutcome {
    summary: Value,
    verification: Option<CliError>,
}

struct PointHost<'a> {
    args: &'a StudyRunArgs,
    quiet: bool,
    prepared: &'a PreparedStudy,
    path: &'a Path,
    index: Option<usize>,
}

fn run_point(
    host: PointHost<'_>,
    point: PreparedPoint,
    used: &mut u64,
) -> Result<PointOutcome, CliError> {
    let args = host.args;
    let prepared = host.prepared;
    let quiet = host.quiet;
    let report = prepared.point_report(&point)?;
    let digest = point.snapshot.digest();
    let receipt = point
        .snapshot
        .prepared_run_receipt()
        .map_err(|error| invalid(&prepared.path, error.to_string(), None))?;
    check_abort(args.study.timeout)?;
    let dispatch = PreparedRunAuthorization::default()
        .authorize_campaign_member(point.snapshot)
        .map_err(|error| invalid(&prepared.path, error, None))?;
    let policy = dispatch.save_policy();
    let started = Instant::now();
    let mut run: SimulationRun =
        SimulationRun::new_prepared(1, now(), ExecutionTarget::current(), receipt.clone());
    run.mark_running().map_err(internal)?;
    let mut pending = dispatch.into_tasks();
    let mut artifacts = HashMap::new();
    let mut executed_netlists = BTreeMap::new();
    let mut retained_bytes = 0u64;
    let mut outcomes = Vec::with_capacity(receipt.tasks().len());
    let mut blocked = HashMap::new();
    let mut verification = None;
    let mut runner = SimulationRunner::new();
    // The run pauses where its results drive comes down to the reserve, and writes on once there
    // is room; Ctrl+C stops the runner, and with it the wait.
    runner.begin_disk_guard(Some(crate::disk_pause::guard(
        rspice_simulation::execution::run_disk::results_free_space(),
        rspice_simulation::execution::run_disk::results_drive_name(),
    )));
    for task_receipt in receipt.tasks() {
        check_abort(args.study.timeout)?;
        let task = pending
            .pop_front()
            .ok_or_else(|| internal("prepared task queue ended early".into()))?;
        let instance_id = task.instance_id();
        let authored = &prepared.document.tasks[prepared.names[&instance_id.to_string()]];
        let label = task.label().to_owned();
        let contracts = task.saved_output_contracts().to_vec();
        let provenance = AnalysisResultProvenance::new_with_source_domain(
            receipt.source_domain(),
            instance_id,
            task.source_revision(),
            task.snapshot_digest(),
            task.dependencies().to_vec(),
        )
        .and_then(|provenance| provenance.with_transient_state(task.transient_state()))
        .map_err(internal)?;
        // Keep authenticated order even for skipped tasks. A failed producer
        // never feeds a consumer. Unrelated branches can still finish.
        if let Some(dependency) = task.dependencies().iter().find_map(|id| blocked.get(id)) {
            let reason = format!("prerequisite task {dependency} did not pass");
            let mut skipped = AnalysisResult::failed(
                0,
                task_receipt.result_analysis_type(),
                label,
                reason.clone(),
                now(),
            );
            skipped.provenance = Some(provenance);
            run.add_analysis(skipped);
            blocked.insert(instance_id, authored.id.as_str());
            outcomes.push(TaskOutcome::new(
                &authored.id,
                instance_id.to_string(),
                TaskStatus::Skipped,
                Some(reason),
            ));
            emit_progress(args, host.index, "task_skipped", &authored.id, None);
            continue;
        }
        executed_netlists.insert(
            instance_id.to_string(),
            Arc::clone(task.executable_netlist()),
        );
        let resolved = task
            .resolve_dependency_artifacts(&artifacts)
            .map_err(|error| internal(error.to_string()))?;
        let producer = resolved
            .artifact_producer()
            .map_err(|error| internal(error.to_string()))?;
        emit_progress(args, host.index, "task_started", &authored.id, None);
        runner
            .start_prepared(resolved, false)
            .map_err(|error| failure::execution(error, &authored.id, args.study.timeout))?;
        let mut next_progress = Instant::now();
        let result = loop {
            if crate::abort::ProcessAbort.is_aborted() {
                runner.abort();
            }
            if let Some(result) = runner.poll_result() {
                break result.map_err(|error| {
                    failure::execution(error, &authored.id, args.study.timeout)
                })?;
            }
            if Instant::now() >= next_progress {
                emit_progress(
                    args,
                    host.index,
                    "task_progress",
                    &authored.id,
                    runner.progress_fraction(),
                );
                next_progress = Instant::now() + Duration::from_millis(250);
            }
            // Drain the bounded runner queue even when routine logs are hidden.
            for line in runner.drain_engine_log() {
                if !quiet {
                    crate::observability::diagnostic("study.engine", None, line.message);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        check_abort(args.study.timeout)?;
        if let Some(artifact) = producer
            .capture(&result, &pending)
            .map_err(|error| internal(error.to_string()))?
        {
            artifacts.insert(instance_id, artifact);
        }
        let mut retained = rspice_simulation::result_conversion::convert(
            result,
            task_receipt.result_analysis_type(),
            &label,
            now,
        );
        retained.provenance = Some(provenance);
        if !retained.success {
            return Err(failure::classified(
                retained
                    .error_message
                    .unwrap_or_else(|| "result conversion failed".into()),
                "result_schema_mismatch",
                rspice_core::SimulationErrorCategory::ResultSchema,
            ));
        }
        if matches!(policy, SavePolicy::RetainEngineProducedResults) {
            materialize_saved_outputs(&mut retained, &contracts);
        } else {
            apply_saved_output_policy(&mut retained, policy, &contracts);
        }
        for output in &retained.saved_output_receipts {
            if let SavedOutputMaterializationStatus::Unavailable { reason } = &output.status {
                return Err(failure::classified(
                    reason.clone(),
                    "requested_signal_unavailable",
                    rspice_core::SimulationErrorCategory::SignalUnavailable,
                ));
            }
        }
        // The results file outlives the run's results store, which goes when this process does:
        // it holds every sample and event change itself, and its digests are of those values.
        retained.read_stored_into_memory().map_err(|unread| {
            let cause = unread.to_string();
            failure::execution(
                SimulationError::ResultStorage(ResultStorageFailure::Io { cause }),
                &authored.id,
                args.study.timeout,
            )
        })?;
        retained.validate_retained_evidence().map_err(|message| {
            failure::classified(
                message,
                "result_schema_mismatch",
                rspice_core::SimulationErrorCategory::ResultSchema,
            )
        })?;
        // Native analysis.success records solver completion. Flipping it
        // would invalidate typed payloads. Task and run verdicts also include
        // every retained verification check.
        point
            .checks
            .verify(task_receipt.result_analysis_type(), &retained)?;
        let reason = verification_failure(&retained);
        let (status, event) = if let Some(reason) = &reason {
            blocked.insert(instance_id, authored.id.as_str());
            run.success = false;
            verification.get_or_insert_with(|| CliError::VerificationFailed {
                message: match host.index {
                    Some(index) => {
                        format!("point {} task {}: {reason}", index + 1, authored.id)
                    }
                    None => format!("task {}: {reason}", authored.id),
                },
            });
            (TaskStatus::Failed, "task_failed")
        } else {
            (TaskStatus::Passed, "task_completed")
        };
        outcomes.push(TaskOutcome::new(
            &authored.id,
            instance_id.to_string(),
            status,
            reason,
        ));
        retained_bytes =
            retained_bytes.saturating_add(retained.result_data_ref().retained_data_bytes());
        if let Some(limit) = policy.maximum_storage_bytes() {
            check_storage(retained_bytes, limit)?;
        }
        run.add_analysis(retained);
        // Once all of a producer's consumers have resolved, release its native
        // solver state. The completed retained result keeps its own evidence.
        artifacts.retain(|producer, _| {
            pending
                .iter()
                .any(|consumer| consumer.dependencies().contains(producer))
        });
        emit_progress(args, host.index, event, &authored.id, Some(1.0));
    }
    let lifecycle = if verification.is_some() {
        SimulationRunLifecycle::Failed
    } else {
        SimulationRunLifecycle::Completed
    };
    run.finish_lifecycle(lifecycle, || Ok(started.elapsed()))
        .map_err(internal)?;
    run.validate_provenance().map_err(internal)?;
    let results = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![ProjectSimulationRun::from_run(&run, |waveform| {
            ProjectWaveformData::from_waveform(waveform, String::new(), true)
        })]
        .into(),
        next_run_id: 1,
        ..Default::default()
    });
    results.validate().map_err(|message| {
        failure::classified(
            message,
            "result_schema_mismatch",
            rspice_core::SimulationErrorCategory::ResultSchema,
        )
    })?;
    let artifact = StudyRunArtifact {
        schema: "rspice.study.results",
        schema_version: super::RESULT_VERSION,
        run_id: crate::observability::run_id(),
        tool: super::super::health::tool_identity(),
        study: &prepared.document,
        preparation: &report,
        results: &results,
        success: run.success,
        task_outcomes: &outcomes,
        executed_netlists: &executed_netlists,
    };
    let path = host.path;
    publish::artifact(path, |output| {
        write_artifact(
            output,
            &artifact,
            policy.maximum_storage_bytes(),
            path,
            args.study.timeout,
            used,
        )
    })
    .map_err(|error| map_atomic_output_error(path, error))?;
    let mut summary = json!({
        "success":run.success,"task_outcomes":outcomes,"study_id":prepared.document.id,
        "task_count":receipt.tasks().len(),"snapshot_digest":digest,
        "dataset_digest":run.dataset_content_digest_with_encoding(rspice_results::result_digest::ResultDigestEncoding::CURRENT),
        "elapsed_seconds":started.elapsed().as_secs_f64(),
        "sign_off_blocker":receipt.sign_off_blocker(),
    });
    if let Some(index) = host.index {
        summary["index"] = json!(index);
        summary["coordinate"] = json!(point.coordinate);
        summary["path"] = json!(path.file_name().and_then(|s| s.to_str()));
    } else {
        summary["output"] = json!(path);
    }
    Ok(PointOutcome {
        summary,
        verification,
    })
}

#[derive(Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum TaskStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Serialize)]
struct TaskOutcome<'a> {
    id: &'a str,
    instance_id: String,
    status: TaskStatus,
    success: bool,
    reason: Option<String>,
}

impl<'a> TaskOutcome<'a> {
    fn new(id: &'a str, instance_id: String, status: TaskStatus, reason: Option<String>) -> Self {
        Self {
            id,
            instance_id,
            status,
            success: matches!(status, TaskStatus::Passed),
            reason,
        }
    }
}

pub(in crate::commands) fn verification_failure(result: &AnalysisResult) -> Option<String> {
    use rspice_core::config::HdlSeverity;
    if let Some(measurement) = failed_verification(result) {
        return Some(format!(
            "measurement {}: {}",
            measurement.name,
            measurement
                .error
                .as_deref()
                .unwrap_or("verification failed")
        ));
    }
    let checks = &result.checks;
    if checks.verdict() != CheckVerdict::Failed {
        return None;
    }
    for check in &checks.assertions {
        if let Some(error) = &check.error {
            return Some(format!("assertion {}: {error}", check.name));
        }
        if check.level == rspice_core::netlist::AssertLevel::Error
            && check.after_stop.is_none()
            && !check.violations.is_empty()
        {
            return Some(format!(
                "assertion {} failed ({} violations)",
                check.name,
                check.violations.len()
            ));
        }
    }
    if let Some(message) = checks
        .hdl
        .iter()
        .find(|m| matches!(m.severity, HdlSeverity::Error | HdlSeverity::Fatal))
    {
        return Some(format!("HDL {:?}: {}", message.severity, message.text));
    }
    if checks.finish.as_ref().is_some_and(|stop| stop.failed()) {
        return Some("HDL execution stopped with a failing status".into());
    }
    Some("safe operating area violation".into())
}

fn failed_verification(
    result: &rspice_results::analysis_result::AnalysisResult,
) -> Option<&rspice_core::MeasureResult> {
    // STB generates optional margin readouts, including explicit unavailable
    // values when the sweep contains no crossover. Those are observations,
    // not authored verification requests. Keep them in the retained evidence
    // without turning a successfully computed response into a failed study.
    // Still reject any failed numeric readout or explicit verification contract.
    let native_stability_readouts = matches!(
        result.result_payload,
        Some(rspice_results::analysis_payload::AnalysisResultPayload::Stb { .. })
    );
    result.measurements.iter().find(|measurement| {
        !measurement.passed
            && (!native_stability_readouts
                || measurement.value.is_some()
                || measurement.raw_value.is_some()
                || measurement.error.is_none()
                || measurement.expected.is_some()
                || measurement.tolerance.is_some()
                || measurement.failure_limit.is_some()
                || measurement.failure_limit_exceeded)
    })
}

#[derive(Serialize)]
struct StudyRunArtifact<'a> {
    schema: &'static str,
    schema_version: u32,
    run_id: &'static str,
    tool: Value,
    study: &'a rspice_simulation::study_document::StudyDocument,
    preparation: &'a Value,
    results: &'a ProjectSimulationResults,
    success: bool,
    task_outcomes: &'a [TaskOutcome<'a>],
    executed_netlists: &'a BTreeMap<String, Arc<str>>,
}

fn write_artifact(
    output: &mut dyn Write,
    artifact: &impl Serialize,
    limit: Option<u64>,
    path: &Path,
    timeout: Option<f64>,
    used: &mut u64,
) -> Result<(), CliError> {
    struct BoundedWriter<'a> {
        output: &'a mut dyn Write,
        bytes: u64,
        limit: Option<u64>,
        failure: Option<CliError>,
        timeout: Option<f64>,
    }
    impl Write for BoundedWriter<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let requested = self.bytes.saturating_add(bytes.len() as u64);
            let admission = check_abort(self.timeout).and_then(|()| {
                self.limit
                    .map_or(Ok(()), |limit| check_storage(requested, limit))
            });
            if let Err(error) = admission {
                let message = error.to_string();
                self.failure = Some(error);
                return Err(std::io::Error::other(message));
            }
            let written = self.output.write(bytes)?;
            self.bytes += written as u64;
            Ok(written)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.output.flush()
        }
    }
    let mut writer = BoundedWriter {
        output,
        bytes: *used,
        limit,
        failure: None,
        timeout,
    };
    let result = serde_json::to_writer(&mut writer, artifact);
    *used = writer.bytes;
    if let Some(error) = writer.failure {
        return Err(error);
    }
    result.map_err(|source| {
        if source.is_io() {
            CliError::output_error(path, std::io::Error::other(source))
        } else {
            CliError::OutputSerializationError {
                path: path.into(),
                source,
            }
        }
    })
}

fn check_storage(bytes: u64, limit: u64) -> Result<(), CliError> {
    if bytes > limit {
        Err(failure::classified(
            format!(
                "study result storage requires {bytes} bytes; a run may take {limit} (retention.disk_per_run_bytes)"
            ),
            "study.storage_limit",
            rspice_core::SimulationErrorCategory::ResourceLimit,
        ))
    } else {
        Ok(())
    }
}

fn emit_progress(
    args: &StudyRunArgs,
    index: Option<usize>,
    event: &str,
    task: &str,
    fraction: Option<f32>,
) {
    if args.progress_json {
        crate::console::diagnostic_line(format_args!(
            "{}",
            crate::observability::envelope(
                "rspice.study.progress",
                json!({
                    "event": event, "task": task, "fraction": fraction, "point_index":index,
                })
            )
        ));
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn internal(message: String) -> CliError {
    CliError::InternalError { message }
}

#[cfg(test)]
mod tests {
    use super::failed_verification;
    use rspice_core::MeasureResult;
    use rspice_results::analysis_payload::AnalysisResultPayload;
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::analysis_type::AnalysisType;

    #[test]
    fn unavailable_native_readouts_do_not_weaken_authored_verification() {
        let mut result = AnalysisResult::new(1, AnalysisType::Stb, "loop", 0.0);
        result.measurements.push(MeasureResult::failed(
            "stb_gain_margin_db",
            "no crossover in the swept band",
        ));
        // Without a typed STB payload even this name is an ordinary failed
        // measurement. Names alone never grant the optional-readout exception.
        assert!(failed_verification(&result).is_some());
        result.result_payload = Some(AnalysisResultPayload::Stb {
            response: std::sync::Arc::new(Default::default()),
        });
        assert!(failed_verification(&result).is_none());
        for contract in 0..6 {
            let mut checked = result.clone();
            let measurement = &mut checked.measurements[0];
            match contract {
                0 => measurement.expected = Some(6.0),
                1 => measurement.tolerance = Some(0.1),
                2 => measurement.failure_limit = Some(6.0),
                3 => measurement.failure_limit_exceeded = true,
                4 => measurement.value = Some(-3.0),
                5 => measurement.raw_value = Some(-3.0),
                _ => unreachable!(),
            }
            assert!(failed_verification(&checked).is_some());
        }
        result.measurements[0].error = None;
        assert!(failed_verification(&result).is_some());
    }
}
