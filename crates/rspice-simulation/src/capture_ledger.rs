//! What a plan's retained evidence costs, output by output.
//!
//! This module owns that arithmetic once. The size a page shows and the
//! preparation-time gate that refuses a run read the same forecast:
//! [`CaptureLedger::total_bytes`] is a projection of [`CaptureLedger::rows`]
//! plus the two plan-level allowances, and both callers read it rather than
//! summing anything of their own.
//!
//! Three things are counted, and they are kept apart because they are
//! attributed differently:
//!
//! * **Output rows.** Each output's bounded estimate, one row per output.
//! * **Shared engine source.** A deferred output is evaluated after the run
//!   against the whole retained engine state of its analyses, and several
//!   deferred outputs on one analysis share that state, so it is one
//!   plan-level line.
//! * **Engine signals.** When the engine keeps signals beyond the outputs
//!   ("Save all", or a block kept at every level), its whole bounded result
//!   allowance is reserved for every enabled analysis regardless of what is
//!   authored, so it is a plan-level line too.
//!
//! Every line is priced over the Run Set exactly once, here, and per
//! analysis, not per plan: [`CaptureWorkload`] carries how many points each
//! analysis is executed at, because participation is a property of the
//! instance.

mod preparation;
pub(crate) use preparation::plan_capture_workloads;
pub use preparation::{plan_capture_workload, validate_plan_saved_output_budget};

use crate::output_contract::SavedOutputPreflightReport;
use crate::output_contract::SavedOutputStorageEstimate;
use crate::output_contract::retained_engine_source_upper_bound_bytes;
use rspice_simulation_contract::saved_output::SavedOutput;

/// One output's line in the ledger.
pub struct CaptureLedgerRow {
    pub name: String,
    /// Bounded bytes for this output, already priced over each producing
    /// analysis's own participation in the Run Set; 0 when only the run can
    /// say.
    pub bytes: u64,
    /// Whether the output's size cannot be proven before the solve.
    pub indeterminate: bool,
}

/// One output whose retained size only the run decides.
///
/// Kept with its reason so a page can name the outputs its total leaves out;
/// such an output never refuses a run.
pub struct IndeterminateOutput {
    pub name: String,
    pub reason: String,
}

/// How many run-set points each analysis is executed at, and how many engine
/// analyses the queue holds.
///
/// Participation is a property of the instance — an analysis declared at the
/// nominal point alone costs one solve, not one per corner — so a scalar point
/// count cannot price a plan: pricing every output at the whole matrix made the
/// fail-closed gate refuse runs that fit, by exactly the factor of the PVT
/// set.
///
/// Both callers resolve it through
/// [`rspice_simulation_contract::run_set::participating_point_keys`], the one resolver
/// the prepared expansion mints its tasks from, so the number the Save page
/// forecasts against and the number preparation refuses against are the same
/// projection of the same queue.
#[derive(Clone)]
pub struct CaptureWorkload {
    points_by_analysis:
        std::collections::HashMap<rspice_vocabulary::product::AnalysisInstanceId, u64>,
    /// Points for an analysis this projection does not name. A caller whose
    /// declared space does not expand exactly states the whole space here,
    /// which is the same fail-closed rule the workload table applies to an
    /// unresolved instance: pricing at zero is how a budget silently shrinks.
    default_points: u64,
    /// Points summed over every engine analysis whose complete result state
    /// Save All reserves. One PSS with a retained spectrum is two of them, so
    /// this is a sum over tasks rather than over authored instances.
    engine_task_points: u64,
}

impl CaptureWorkload {
    /// Every analysis at every declared point.
    ///
    /// What a caller states when there is nothing to narrow against — no
    /// global axes, or a composition that proposes its points from feedback.
    #[must_use]
    pub fn uniform(points: u64, engine_analysis_count: usize) -> Self {
        let points = points.max(1);
        Self {
            points_by_analysis: std::collections::HashMap::new(),
            default_points: points,
            engine_task_points: points
                .saturating_mul(u64::try_from(engine_analysis_count).unwrap_or(u64::MAX)),
        }
    }

    /// No point of any analysis, to be filled in for a part of a run.
    fn none() -> Self {
        Self {
            points_by_analysis: std::collections::HashMap::new(),
            default_points: 0,
            engine_task_points: 0,
        }
    }

    /// A projection that prices each named analysis at its own participation.
    #[must_use]
    pub fn narrowed(
        points_by_analysis: std::collections::HashMap<
            rspice_vocabulary::product::AnalysisInstanceId,
            u64,
        >,
        default_points: u64,
        engine_task_points: u64,
    ) -> Self {
        Self {
            points_by_analysis,
            default_points: default_points.max(1),
            engine_task_points,
        }
    }

    /// Points one analysis is executed at.
    #[must_use]
    pub fn points_for(&self, analysis: rspice_vocabulary::product::AnalysisInstanceId) -> u64 {
        self.points_by_analysis
            .get(&analysis)
            .copied()
            .unwrap_or(self.default_points)
    }

    #[must_use]
    pub const fn default_points(&self) -> u64 {
        self.default_points
    }

    /// Points summed over every engine analysis in the queue.
    #[must_use]
    pub const fn engine_task_points(&self) -> u64 {
        self.engine_task_points
    }
}

/// What one output's bounded estimate costs over the queue that retains it.
///
/// `None` where the size cannot be bounded before the solve — an output whose
/// cost is not a number is not a number this may invent.
///
/// The one owner of "bytes × participation", so a surface that prices a single
/// output and the ledger that sums them cannot disagree.
///
/// A report that names no analysis — a fixture, or an output whose parts could
/// not be attributed — is priced at the caller's default, which is the whole
/// declared space.
#[must_use]
pub fn priced_output_bytes(
    report: &SavedOutputPreflightReport,
    workload: &CaptureWorkload,
) -> Option<u64> {
    let SavedOutputStorageEstimate::ExactBytes(bytes) = report.storage_estimate() else {
        return None;
    };
    if report.bytes_by_analysis().is_empty() {
        return Some(bytes.saturating_mul(workload.default_points()));
    }
    Some(
        report
            .bytes_by_analysis()
            .iter()
            .fold(0u64, |total, (analysis, analysis_bytes)| {
                total.saturating_add(analysis_bytes.saturating_mul(workload.points_for(*analysis)))
            }),
    )
}

/// The plan's retained-evidence forecast, partitioned the way it is printed.
pub struct CaptureLedger {
    rows: Vec<CaptureLedgerRow>,
    /// Retained engine state shared by deferred outputs, counted once for the
    /// plan.
    shared_source_bytes: u64,
    /// Engine results kept beyond the outputs for every engine task.
    engine_ceiling_bytes: Option<u64>,
    indeterminate: Vec<IndeterminateOutput>,
    /// Outputs that stream to the store at every point the solve accepts.
    streamed: usize,
}

impl CaptureLedger {
    /// Price one effective output set.
    ///
    /// `reports` is parallel to `outputs`, as the preflight produces it.
    /// `engine_keeps_signals` says whether the engine keeps signals beyond
    /// the outputs: under "Save all", or for a block kept at every level.
    /// `workload` says how many run-set points each analysis is executed at
    /// and how many engine analyses the queue holds; both callers build it
    /// through [`rspice_simulation_contract::run_set::participating_point_keys`],
    /// the resolver the prepared expansion mints tasks from.
    #[must_use]
    pub fn resolve(
        outputs: &[SavedOutput],
        reports: &[SavedOutputPreflightReport],
        engine_keeps_signals: bool,
        workload: &CaptureWorkload,
    ) -> Self {
        let mut rows = Vec::with_capacity(outputs.len());
        let mut indeterminate = Vec::new();
        let mut streamed = 0;
        let mut shared_source_analyses = std::collections::HashSet::new();
        for (output, report) in outputs.iter().zip(reports) {
            let mut row = CaptureLedgerRow {
                name: output.name.clone(),
                bytes: 0,
                indeterminate: false,
            };
            match (
                priced_output_bytes(report, workload),
                report.storage_estimate(),
            ) {
                (Some(priced), _) => row.bytes = priced,
                (None, SavedOutputStorageEstimate::Indeterminate { reason }) => {
                    row.indeterminate = true;
                    indeterminate.push(IndeterminateOutput {
                        name: output.name.clone(),
                        reason: reason.clone(),
                    });
                }
                (None, SavedOutputStorageEstimate::ExactBytes(_)) => {}
            }
            rows.push(row);
            shared_source_analyses
                .extend(report.retained_engine_source_analysis_ids().iter().copied());
            streamed += usize::from(!report.streamed_analysis_ids().is_empty());
        }
        let per_analysis_engine_bytes = retained_engine_source_upper_bound_bytes(1);
        let engine_points = if engine_keeps_signals {
            workload.engine_task_points()
        } else {
            0
        };
        Self {
            rows,
            // When the engine's result set is already reserved below,
            // reserving the deferred share on top would count the same
            // retained state twice.
            shared_source_bytes: if engine_keeps_signals {
                0
            } else {
                shared_source_analyses.iter().fold(0u64, |total, analysis| {
                    total.saturating_add(
                        per_analysis_engine_bytes.saturating_mul(workload.points_for(*analysis)),
                    )
                })
            },
            engine_ceiling_bytes: (engine_keeps_signals || engine_points > 0)
                .then(|| per_analysis_engine_bytes.saturating_mul(engine_points)),
            indeterminate,
            streamed,
        }
    }

    /// The outputs, in the plan's order.
    #[must_use]
    pub fn rows(&self) -> &[CaptureLedgerRow] {
        &self.rows
    }

    #[must_use]
    pub const fn shared_source_bytes(&self) -> u64 {
        self.shared_source_bytes
    }

    #[must_use]
    pub const fn engine_ceiling_bytes(&self) -> Option<u64> {
        self.engine_ceiling_bytes
    }

    #[must_use]
    pub fn indeterminate(&self) -> &[IndeterminateOutput] {
        &self.indeterminate
    }

    /// The whole forecast: every row plus every plan-level line. Its
    /// plan-level lines are ceilings, so the limit is checked against
    /// [`Self::proven_bytes`] instead.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.rows
            .iter()
            .fold(self.shared_source_bytes, |total, row| {
                total.saturating_add(row.bytes)
            })
            .saturating_add(self.engine_ceiling_bytes.unwrap_or(0))
    }

    /// What the plan writes at least: the outputs' rows, each priced at the
    /// points its analyses fix before the solve. The plan-level lines are
    /// ceilings, and a streamed output adds what only the solve decides; the
    /// store counts both against the limit as the run writes them.
    #[must_use]
    pub fn proven_bytes(&self) -> u64 {
        self.rows
            .iter()
            .fold(0u64, |total, row| total.saturating_add(row.bytes))
    }

    #[must_use]
    pub fn indeterminate_count(&self) -> usize {
        self.indeterminate.len()
    }

    /// Outputs that stream to the store at every point the solve accepts.
    #[must_use]
    pub const fn streamed_count(&self) -> usize {
        self.streamed
    }

    /// Outputs a run captures.
    #[must_use]
    pub fn output_count(&self) -> usize {
        self.rows.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_simulation_contract::saved_output::SavedOutputCompatibility;

    fn output(name: &str, expression: &str) -> SavedOutput {
        SavedOutput::new(
            name,
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("test output")
    }

    fn exact(bytes: u64) -> SavedOutputPreflightReport {
        SavedOutputPreflightReport::exact_for_test(bytes)
    }

    fn exact_for(
        analysis: rspice_vocabulary::product::AnalysisInstanceId,
        bytes: u64,
    ) -> SavedOutputPreflightReport {
        SavedOutputPreflightReport::exact_for_analysis_test(analysis, bytes)
    }

    /// A transient declared at the nominal point alone costs one point, not
    /// the whole PVT set: the preparation gate fails closed against the same
    /// number, and pricing it at the matrix refused runs that fit.
    #[test]
    fn each_analysis_is_priced_at_its_own_participation() {
        use rspice_vocabulary::product::AnalysisInstanceId;

        let nominal = AnalysisInstanceId::new();
        let everywhere = AnalysisInstanceId::new();
        let outputs = vec![output("a", "V(n)"), output("b", "V(m)")];
        let reports = vec![exact_for(nominal, 100), exact_for(everywhere, 100)];
        let workload = CaptureWorkload::narrowed(
            std::collections::HashMap::from([(nominal, 1), (everywhere, 27)]),
            27,
            28,
        );
        let ledger = CaptureLedger::resolve(&outputs, &reports, false, &workload);
        assert_eq!(
            ledger.total_bytes(),
            100 + 100 * 27,
            "the nominal-only analysis costs one point, not the whole matrix"
        );
        let uniform =
            CaptureLedger::resolve(&outputs, &reports, false, &CaptureWorkload::uniform(27, 2));
        assert_eq!(uniform.total_bytes(), 200 * 27);
    }

    #[test]
    fn kept_signals_reserve_every_engine_task_once_at_its_run_set_points() {
        let selected = rspice_vocabulary::product::AnalysisInstanceId::new();
        let native = rspice_vocabulary::product::AnalysisInstanceId::new();
        let outputs = vec![output("a", "V(n)"), output("b", "V(m)")];
        let reports = vec![exact_for(selected, 100), exact_for(selected, 200)];
        let workload = CaptureWorkload::narrowed(
            std::collections::HashMap::from([(selected, 1), (native, 3)]),
            3,
            4,
        );
        let ledger = CaptureLedger::resolve(&outputs, &reports, true, &workload);
        let engine_bytes = retained_engine_source_upper_bound_bytes(4);
        assert_eq!(ledger.engine_ceiling_bytes(), Some(engine_bytes));
        assert_eq!(ledger.total_bytes(), engine_bytes + 300);
        assert_eq!(ledger.proven_bytes(), 300, "a ceiling never refuses");
        assert!(ledger.indeterminate().is_empty());
    }

    #[test]
    fn the_total_is_the_rows_and_nothing_but_the_rows() {
        let outputs = vec![output("a", "V(x1.n)"), output("b", "V(x2.n)")];
        let reports = vec![exact(100), exact(250)];
        let ledger =
            CaptureLedger::resolve(&outputs, &reports, false, &CaptureWorkload::uniform(3, 2));
        assert_eq!(ledger.rows().len(), 2, "one row per output");
        assert_eq!(ledger.rows()[0].name, "a");
        assert_eq!(ledger.rows()[0].bytes, 100 * 3);
        assert_eq!(ledger.rows()[1].bytes, 250 * 3);
        assert_eq!(
            ledger.total_bytes(),
            ledger.rows().iter().map(|row| row.bytes).sum::<u64>()
                + ledger.shared_source_bytes()
                + ledger.engine_ceiling_bytes().unwrap_or(0),
            "the total is a projection of the printed lines, not a second walk"
        );
    }

    #[test]
    fn kept_signals_reserve_the_engine_ceiling_instead_of_the_deferred_share() {
        let outputs = vec![output("a", "V(x1.n)")];
        let reports = vec![exact(64)];
        let ledger =
            CaptureLedger::resolve(&outputs, &reports, true, &CaptureWorkload::uniform(2, 3));
        assert_eq!(ledger.shared_source_bytes(), 0);
        assert_eq!(
            ledger.engine_ceiling_bytes(),
            Some(retained_engine_source_upper_bound_bytes(3).saturating_mul(2))
        );
        assert_eq!(
            ledger.total_bytes(),
            64 * 2
                + ledger
                    .engine_ceiling_bytes()
                    .expect("kept signals reserve one")
        );
    }

    #[test]
    fn an_unprovable_output_is_named_with_its_reason_rather_than_priced_at_zero() {
        let outputs = vec![output("a", "V(x1.n)")];
        let reports = vec![SavedOutputPreflightReport::invalid("no retained source")];
        let ledger =
            CaptureLedger::resolve(&outputs, &reports, false, &CaptureWorkload::uniform(1, 1));
        assert_eq!(ledger.indeterminate_count(), 1);
        assert_eq!(ledger.indeterminate()[0].name, "a");
        assert_eq!(ledger.indeterminate()[0].reason, "no retained source");
        assert!(ledger.rows()[0].indeterminate);
        assert_eq!(ledger.total_bytes(), 0);
    }
}
