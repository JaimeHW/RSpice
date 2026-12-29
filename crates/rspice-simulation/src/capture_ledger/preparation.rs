//! Capture workload and storage gates evaluated before task expansion.

use super::CaptureLedger;
use crate::preparation::{PreparationError, PreparationStage};
use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::output_policy::OutputSelectionMode;
use rspice_simulation_contract::saved_output::SavedOutput;
use rspice_vocabulary::product::AnalysisInstanceId;

/// How many Run Set points each queued task is executed at.
///
/// The queue this gate is handed is the plan's, before PVT expansion, and each
/// task carries the participation its analysis declared. Resolving it here
/// through [`rspice_simulation_contract::run_set::participating_point_keys`] — the same
/// resolver that mints the expanded tasks — is what stops the gate charging a
/// nominal-only analysis for every corner of the matrix.
///
/// Fails closed twice: a space that does not expand exactly, and a
/// participation that does not resolve against it, are both priced at the
/// whole declared space. The expansion refuses the second case by name a few
/// steps later, so over-pricing here never becomes the reason a valid run is
/// refused.
pub fn plan_capture_workload<'a>(
    run_set: &rspice_simulation_contract::run_set::RunSetState,
    reference: rspice_simulation_contract::run_set::ReferencePoint,
    tasks: impl ExactSizeIterator<Item = (AnalysisInstanceId, &'a AnalysisRunAt)>,
) -> crate::capture_ledger::CaptureWorkload {
    use crate::capture_ledger::CaptureWorkload;
    use rspice_simulation_contract::run_set;

    let matrix = u64::try_from(run_set.point_count())
        .unwrap_or(u64::MAX)
        .max(1);
    let points = match run_set::resolve(run_set) {
        Some(points) if run_set.spans_points() && !points.is_empty() => points,
        _ => return CaptureWorkload::uniform(matrix, tasks.len()),
    };

    let mut points_by_analysis: std::collections::HashMap<AnalysisInstanceId, u64> =
        std::collections::HashMap::new();
    let mut engine_task_points = 0u64;
    for (instance_id, run_at) in tasks {
        let count = run_set::participating_point_keys(run_at, &points, reference)
            .map_or(matrix, |keys| {
                u64::try_from(keys.len()).unwrap_or(u64::MAX).max(1)
            });
        // Several tasks can carry one instance identity — a PSS keeps its
        // spectrum companion under the same analysis — so the analysis is
        // priced at the widest participation any of them declared.
        points_by_analysis
            .entry(instance_id)
            .and_modify(|held| *held = (*held).max(count))
            .or_insert(count);
        engine_task_points = engine_task_points.saturating_add(count);
    }
    CaptureWorkload::narrowed(points_by_analysis, matrix, engine_task_points)
}

/// Refuse a plan whose retained evidence provably would not fit the cap on
/// one run's disk, `storage_limit`, when one is set; with none, nothing is
/// refused here.
///
/// Only a lower bound refuses: [`CaptureLedger::proven_bytes`], from the same
/// fold over the same outputs the Save panel's size reads, priced over the
/// same per-analysis workload. A ceiling never does — an engine's result-value
/// allowance or a transient's unknown point count says what a run might
/// write, not what it will — and neither does an output whose size only the
/// run decides, such as an expression: it is left out of the bound and runs.
/// The store counts the bytes the run actually writes against the same
/// ceiling and stops the run where they cross it.
pub fn validate_plan_saved_output_budget<'a>(
    outputs: &[SavedOutput],
    tasks: impl Iterator<Item = (AnalysisInstanceId, &'a AnalysisSpec)> + Clone,
    workload: &crate::capture_ledger::CaptureWorkload,
    output_selection_mode: OutputSelectionMode,
    storage_limit: Option<u64>,
    profile: rspice_core::analysis::ac::AcSweepProfile,
) -> Result<(), PreparationError> {
    let Some(storage_limit) = storage_limit else {
        return Ok(());
    };
    let reports = outputs
        .iter()
        .map(|output| {
            crate::output_contract::preflight_saved_output_with_profile(
                output,
                tasks.clone(),
                profile,
            )
        })
        .collect::<Vec<_>>();
    let ledger = CaptureLedger::resolve(
        outputs,
        &reports,
        output_selection_mode == OutputSelectionMode::SaveAll,
        workload,
    );
    let forecast = ledger.proven_bytes();
    if forecast > storage_limit {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "Saved outputs need at least {}, more than a run's {} storage limit",
                rspice_simulation_contract::run_set::format_bytes(forecast),
                rspice_simulation_contract::run_set::format_bytes(storage_limit)
            ),
        ));
    }
    Ok(())
}
