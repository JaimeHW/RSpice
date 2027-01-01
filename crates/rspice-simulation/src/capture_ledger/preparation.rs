//! Capture workload and storage gates evaluated before task expansion.

use crate::preparation::{PreparationError, PreparationStage};
use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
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
    nominal: &rspice_simulation_contract::run_set::NominalPoint,
    tasks: impl ExactSizeIterator<Item = (AnalysisInstanceId, &'a AnalysisRunAt)>,
) -> crate::capture_ledger::CaptureWorkload {
    plan_capture_workloads(run_set, nominal, tasks, 1, &|_| 0).remove(0)
}

/// [`plan_capture_workload`] of each of `parts` parts of the run's points,
/// `part_of` saying which part the point with a key is in: together they are
/// the whole run. A space that does not expand is in the first part whole.
pub(crate) fn plan_capture_workloads<'a>(
    run_set: &rspice_simulation_contract::run_set::RunSetState,
    nominal: &rspice_simulation_contract::run_set::NominalPoint,
    tasks: impl ExactSizeIterator<Item = (AnalysisInstanceId, &'a AnalysisRunAt)>,
    parts: usize,
    part_of: &dyn Fn(&str) -> usize,
) -> Vec<crate::capture_ledger::CaptureWorkload> {
    use crate::capture_ledger::CaptureWorkload;
    use rspice_simulation_contract::run_set;

    let matrix = u64::try_from(run_set.point_count())
        .unwrap_or(u64::MAX)
        .max(1);
    let points = match run_set::resolve(run_set) {
        Some(points) if run_set.spans_points() && !points.is_empty() => points,
        _ => {
            let mut workloads = vec![CaptureWorkload::none(); parts];
            workloads[0] = CaptureWorkload::uniform(matrix, tasks.len());
            return workloads;
        }
    };
    let mut in_part = vec![0u64; parts];
    if parts == 1 {
        in_part[0] = matrix;
    } else {
        for point in &points {
            in_part[part_of(&point.point_key())] += 1;
        }
    }

    let mut workloads = vec![CaptureWorkload::none(); parts];
    for (workload, points) in workloads.iter_mut().zip(&in_part) {
        workload.default_points = *points;
    }
    for (instance_id, run_at) in tasks {
        let mut counts = vec![0u64; parts];
        match run_set::participating_point_keys(run_at, &points, nominal) {
            Ok(keys) if parts == 1 => {
                counts[0] = u64::try_from(keys.len()).unwrap_or(u64::MAX).max(1);
            }
            Ok(keys) => keys.iter().for_each(|key| counts[part_of(key)] += 1),
            Err(_) => counts.clone_from(&in_part),
        }
        for (workload, count) in workloads.iter_mut().zip(counts) {
            // Several tasks can carry one instance identity — a PSS keeps its
            // spectrum companion under the same analysis — so the analysis is
            // priced at the widest participation any of them declared.
            workload
                .points_by_analysis
                .entry(instance_id)
                .and_modify(|held| *held = (*held).max(count))
                .or_insert(count);
            workload.engine_task_points = workload.engine_task_points.saturating_add(count);
        }
    }
    workloads
}

/// Refuse a plan whose retained evidence provably would not fit the cap on
/// one run's disk, `storage_limit`, when one is set; with none, nothing is
/// refused here.
///
/// Only a lower bound refuses: [`CaptureLedger::proven_bytes`], from the same
/// fold over the same outputs the Save panel's size reads, priced over the
/// same per-analysis workload, as `proven` works it out when there is a cap to
/// hold it against. A ceiling never does — an engine's result-value
/// allowance or a transient's unknown point count says what a run might
/// write, not what it will — and neither does an output whose size only the
/// run decides, such as an expression: it is left out of the bound and runs.
/// The store counts the bytes the run actually writes against the same
/// ceiling and stops the run where they cross it.
pub fn validate_plan_saved_output_budget(
    storage_limit: Option<u64>,
    proven: impl FnOnce() -> u64,
) -> Result<(), PreparationError> {
    let Some(storage_limit) = storage_limit else {
        return Ok(());
    };
    let forecast = proven();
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
