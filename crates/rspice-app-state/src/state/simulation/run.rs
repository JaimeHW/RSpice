//! Application run ownership with a live monotonic clock and provisional display.

use super::*;
use crate::product::AnalysisInstanceId;
use rspice_formats::project_results::ProjectSimulationRun;
use rspice_results::monte_carlo_draws::contributions::TrialContributions;
use rspice_results::run::SimulationRun as RetainedRun;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, PoisonError};

pub use rspice_results::run::{ResultsStorageBudget, ResultsStorageStop};

#[derive(Debug, Clone)]
pub struct SimulationRun {
    pub data: RetainedRun<AnalysisResult>,
    elapsed_started_at: Option<crate::time_compat::Instant>,
    /// The tasks running again in the run, while they do: each one's new
    /// result takes the place of its old one.
    running_again: Vec<AnalysisInstanceId>,
    /// What each quantity its Monte Carlo trials drew does to the
    /// specifications measured over them, as worked out, kept for as long
    /// as the run.
    contributions: ContributionsCache,
}

/// A run's Monte Carlo contributions, worked out once each in the
/// background: one per set of trials, under the stamp of what it was worked
/// out from. A clone of the run shares them.
#[derive(Debug, Clone, Default)]
pub struct ContributionsCache(Arc<Mutex<Vec<KeptContributions>>>);

/// One set of trials' contributions: the set, the stamp of what they were
/// worked out from, and what was found.
type KeptContributions = (u64, u64, Arc<TrialContributions>);

impl ContributionsCache {
    /// The contributions of the set of trials `set`, if they were worked
    /// out from what `stamp` names.
    #[must_use]
    pub fn get(&self, set: u64, stamp: u64) -> Option<Arc<TrialContributions>> {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.iter()
            .find(|(kept_set, kept_stamp, _)| *kept_set == set && *kept_stamp == stamp)
            .map(|(_, _, found)| Arc::clone(found))
    }

    /// Keep `found` as the contributions of the set `set`, worked out from
    /// what `stamp` names, in place of any the set had.
    pub fn keep(&self, set: u64, stamp: u64, found: Arc<TrialContributions>) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|(kept_set, _, _)| *kept_set != set);
        kept.push((set, stamp, found));
    }
}

impl Deref for SimulationRun {
    type Target = RetainedRun<AnalysisResult>;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}
impl DerefMut for SimulationRun {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.data
    }
}

impl From<&SimulationRun> for ProjectSimulationRun {
    fn from(run: &SimulationRun) -> Self {
        Self::from_run(&run.data, super::analysis_result::capture_waveform)
    }
}

impl AsRef<RetainedRun<AnalysisResult>> for SimulationRun {
    fn as_ref(&self) -> &RetainedRun<AnalysisResult> {
        &self.data
    }
}

impl AsMut<RetainedRun<AnalysisResult>> for SimulationRun {
    fn as_mut(&mut self) -> &mut RetainedRun<AnalysisResult> {
        &mut self.data
    }
}

impl SimulationRun {
    pub fn from_restored(data: RetainedRun<AnalysisResult>) -> Self {
        Self {
            data,
            elapsed_started_at: None,
            running_again: Vec::new(),
            contributions: ContributionsCache::default(),
        }
    }

    /// Create current run evidence and start its live monotonic clock.
    pub fn new(run_number: u64) -> Self {
        let timestamp = Self::current_timestamp();
        Self {
            data: RetainedRun::new(run_number, timestamp, ExecutionTarget::current())
                .with_local_start_label(Self::local_offset(timestamp)),
            elapsed_started_at: Some(crate::time_compat::Instant::now()),
            running_again: Vec::new(),
            contributions: ContributionsCache::default(),
        }
    }

    pub fn new_prepared(run_number: u64, receipt: PreparedRunReceipt) -> Self {
        let timestamp = Self::current_timestamp();
        Self {
            data: RetainedRun::new_prepared(
                run_number,
                timestamp,
                ExecutionTarget::current(),
                receipt,
            )
            .with_local_start_label(Self::local_offset(timestamp)),
            elapsed_started_at: Some(crate::time_compat::Instant::now()),
            running_again: Vec::new(),
            contributions: ContributionsCache::default(),
        }
    }

    /// What the run's Monte Carlo trials drew, worked out against the
    /// specifications measured over them, as far as it has been.
    #[must_use]
    pub const fn contributions(&self) -> &ContributionsCache {
        &self.contributions
    }

    /// Seal retained judgments and duration before releasing the live clock.
    /// A run some of whose tasks ran again took the time it took before and
    /// the time they took.
    pub fn finish_lifecycle(&mut self, terminal: SimulationRunLifecycle) -> Result<(), String> {
        let was_terminal = self.lifecycle.is_terminal();
        let started = self.elapsed_started_at;
        let id = self.id;
        let before = std::time::Duration::try_from_secs_f64(self.elapsed_time).unwrap_or_default();
        self.data.finish_lifecycle(terminal, || {
            started
                .ok_or_else(|| format!("simulation run {id} has no recorded start time"))
                .map(|started| before + started.elapsed())
        })?;
        if !was_terminal {
            self.elapsed_started_at = None;
            self.running_again.clear();
        }
        Ok(())
    }

    /// Open the ended run to run `tasks` of it again: it runs again from
    /// now, and each task's new result takes the place of its old one.
    pub fn reopen_to_run_again(&mut self, tasks: Vec<AnalysisInstanceId>) -> Result<(), String> {
        self.data.reopen_to_run_again()?;
        self.elapsed_started_at = Some(crate::time_compat::Instant::now());
        self.running_again = tasks;
        Ok(())
    }

    /// Whether `instance` is a task running again in the run.
    #[must_use]
    pub fn runs_again(&self, instance: AnalysisInstanceId) -> bool {
        self.running_again.contains(&instance)
    }

    pub fn restore_lifecycle(
        &mut self,
        lifecycle: SimulationRunLifecycle,
        elapsed: f64,
    ) -> Result<(), String> {
        self.data.restore_lifecycle(lifecycle, elapsed)?;
        self.elapsed_started_at = None;
        Ok(())
    }

    /// The transient of the run its results storage stopped, if one was.
    #[must_use]
    pub fn results_storage_stop(&self) -> Option<&ResultsStorageStop> {
        self.data.results_storage_stop.as_ref()
    }

    /// Say that the volume holding the run's results store filled, or its results reached its
    /// plan's storage budget, and stopped `stop.analysis`.
    pub fn stop_on_results_storage(&mut self, stop: ResultsStorageStop) {
        self.data.results_storage_stop = Some(stop);
    }

    /// How the segment the analysis `label` is kept in ends: stopped as the run's results
    /// storage stopped it, for the analysis it stopped, else completed.
    #[must_use]
    pub fn segment_end_of(&self, label: &str) -> rspice_results_store::RunStatus {
        self.results_storage_stop()
            .filter(|stop| stop.analysis == label)
            .map_or(
                rspice_results_store::RunStatus::Completed,
                ResultsStorageStop::segment_end,
            )
    }

    #[must_use]
    pub fn prepared_receipt(&self) -> Option<&PreparedRunReceipt> {
        self.data.prepared_receipt()
    }

    /// How many of this run's tasks failed, and of how many: one answer for
    /// the run chip and the status bar alike, so the two cannot disagree.
    ///
    /// The tasks are those its receipt prepared, or the analyses it kept
    /// where it kept more. A task that kept no result, or kept a failed one,
    /// failed, and a run that did not succeed failed at least one. A failure
    /// is one count however many lines the run's log gives it.
    #[must_use]
    pub fn failed_tasks(&self) -> (usize, usize) {
        let tasks = self
            .prepared_receipt()
            .map_or(0, |receipt| receipt.tasks().len())
            .max(self.analyses.len())
            .max(1);
        let solved = self
            .analyses
            .iter()
            .filter(|analysis| analysis.error_message.is_none())
            .count();
        let failed = tasks.saturating_sub(solved).max(usize::from(!self.success));
        (failed, tasks)
    }

    #[must_use]
    pub fn execution_identity(&self) -> Option<SimulationExecutionIdentity> {
        self.data.execution_identity()
    }

    /// What the checks of this run's analyses say of it, worst first: a
    /// `$error` in one analysis fails the run whatever the others reported.
    /// `None` when no analysis reported a check, because a run that checked
    /// nothing has not passed anything.
    #[must_use]
    pub fn check_verdict(&self) -> Option<rspice_results::analysis_result::CheckVerdict> {
        self.data
            .analyses
            .iter()
            .filter(|analysis| !analysis.checks.is_empty())
            .map(|analysis| analysis.checks.verdict())
            .max()
    }

    /// Publish or refresh the single provisional result for an in-flight
    /// prepared task. This does not change run success: the task has not
    /// reached a terminal outcome yet.
    ///
    /// Where the result now is among the run's analyses, and the provisional
    /// result it replaced, for the caller to let go of where its size costs
    /// no frame.
    pub fn upsert_live_analysis(
        &mut self,
        mut analysis: AnalysisResult,
    ) -> Result<(usize, Option<AnalysisResult>), String> {
        if !analysis.is_live_partial() {
            return Err("only a live partial analysis can use provisional retention".to_owned());
        }
        let instance = analysis
            .provenance()
            .map(AnalysisResultProvenance::source_instance_id)
            .ok_or_else(|| "live partial analysis has no prepared-task provenance".to_owned())?;
        if let Some(index) = self.analyses.iter().position(|existing| {
            existing
                .provenance()
                .is_some_and(|provenance| provenance.source_instance_id() == instance)
        }) {
            if !self.analyses[index].is_live_partial() && !self.runs_again(instance) {
                return Err(format!(
                    "prepared task {instance} already has a terminal retained result"
                ));
            }
            analysis.id = self.analyses[index].id;
            let replaced = std::mem::replace(&mut self.analyses[index], analysis);
            self.validate_provenance()?;
            Ok((index, Some(replaced)))
        } else {
            if analysis.id == 0
                || self
                    .analyses
                    .iter()
                    .any(|existing| existing.id == analysis.id)
            {
                analysis.id = self.next_available_analysis_id();
            }
            self.analyses.push(analysis);
            self.validate_provenance()?;
            Ok((self.analyses.len() - 1, None))
        }
    }

    /// Replace the provisional prefix for this exact task, or append the
    /// terminal result when no live presentation was published.
    ///
    /// The result's samples go into a results store segment first, so the
    /// run holds windows of it and a saved project names the segment. A
    /// store that cannot take them leaves them in memory, said in the log,
    /// and the next save tries again.
    ///
    /// The provisional result it replaced comes back, for the caller to let
    /// go of where its size costs no frame.
    #[must_use = "the replaced provisional result is let go of away from the frame"]
    pub fn replace_live_or_add_analysis(
        &mut self,
        mut analysis: AnalysisResult,
    ) -> Option<AnalysisResult> {
        // The analysis its results storage stopped, its own segment left unclosed, ends stopped
        // in the segment it is kept in again, as it would have in its own.
        let ended = self.segment_end_of(&analysis.label);
        if let Err(error) = super::run_store::store_analysis_ending(&mut analysis.data, ended) {
            log::warn!("{}: {error}", analysis.label);
        }
        self.replace_live_or_add_stored_analysis(analysis)
    }

    /// [`Self::replace_live_or_add_analysis`] for a result whose samples
    /// are all in the results store already, as a run that wrote them there
    /// as it ran leaves them: keeping it walks none of its signals.
    #[must_use = "the replaced provisional result is let go of away from the frame"]
    pub fn replace_live_or_add_stored_analysis(
        &mut self,
        mut analysis: AnalysisResult,
    ) -> Option<AnalysisResult> {
        // A task running again replaces the result it had, wherever the
        // run keeps it.
        let matching_live = analysis.provenance().and_then(|provenance| {
            let instance = provenance.source_instance_id();
            let again = self.runs_again(instance);
            self.analyses.iter().position(|existing| {
                (again || existing.is_live_partial())
                    && existing
                        .provenance()
                        .is_some_and(|provenance| provenance.source_instance_id() == instance)
            })
        });
        if let Some(index) = matching_live {
            self.share_draws_with_earlier(&mut analysis.data);
            analysis.id = self.analyses[index].id;
            if !analysis.success {
                self.success = false;
            }
            Some(std::mem::replace(&mut self.analyses[index], analysis))
        } else {
            self.add_analysis(analysis);
            None
        }
    }

    /// Why this run cannot read its samples: its results store gone from every
    /// folder, or there and damaged. `None` when every sample reads.
    pub fn unread_results(&self) -> Option<String> {
        super::run_store::unread_reason(self.analyses.iter().map(|analysis| &analysis.data))
    }

    /// How far the first checks of the kept segments this run reads got, as
    /// work done of work known, while any is still being checked.
    pub fn checking_results(&self) -> Option<(u64, u64)> {
        super::run_store::checking_progress(self.analyses.iter().map(|analysis| &analysis.data))
    }

    /// Append a finished analysis that no prepared task produced (an imported
    /// dataset), its samples kept in a results store segment first as
    /// [`Self::replace_live_or_add_analysis`] keeps them.
    pub fn keep_analysis(&mut self, mut analysis: AnalysisResult) {
        if let Err(error) = super::run_store::store_analysis(&mut analysis.data) {
            log::warn!("{}: {error}", analysis.label);
        }
        self.add_analysis(analysis);
    }

    /// Whether any analysis of the run holds samples in memory rather than in
    /// a results store.
    #[must_use]
    pub fn holds_samples_in_memory(&self) -> bool {
        self.analyses
            .iter()
            .any(|analysis| super::run_store::holds_samples_in_memory(&analysis.data))
    }

    /// Put every sample the run's analyses hold in memory into results store
    /// segments. Stops at the first analysis the store cannot take.
    pub fn store_samples(&mut self) -> Result<(), String> {
        for analysis in &mut self.data.analyses {
            if super::run_store::holds_samples_in_memory(&analysis.data) {
                super::run_store::store_analysis(&mut analysis.data)
                    .map_err(|error| format!("{}: {error}", analysis.label))?;
            }
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_elapsed_time(&mut self, elapsed: f64) {
        self.elapsed_time = elapsed;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn find_analysis(&self, analysis_type: AnalysisType) -> Option<&AnalysisResult> {
        self.analyses
            .iter()
            .find(|a| a.analysis_type == analysis_type)
    }

    fn current_timestamp() -> f64 {
        crate::time_compat::unix_epoch().as_secs_f64()
    }

    /// The reader's zone at the run's start, which its label states it in.
    fn local_offset(timestamp: f64) -> i32 {
        crate::time_compat::local_offset_seconds(timestamp as i64)
    }

    /// The date and time the run started on this host's clock:
    /// `21 Nov 2026, 1:04:01 PM`.
    #[must_use]
    pub fn start_stamp(&self) -> Option<String> {
        self.data
            .local_start_stamp(Self::local_offset(self.timestamp))
    }

    /// The run's name, its label without the start it carries.
    #[must_use]
    pub fn name(&self) -> &str {
        self.data.name(Self::local_offset(self.timestamp))
    }

    /// The name the run has beside its number: `Rerun of Run 1: 3 failed
    /// points` for `Run 4 · Rerun of Run 1: 3 failed points`. `None` for a
    /// run named by its number alone.
    #[must_use]
    pub fn own_name(&self) -> Option<&str> {
        let name = self.name();
        let number = format!("Run {}", self.id);
        if name == number {
            return None;
        }
        Some(
            name.strip_prefix(&number)
                .and_then(|rest| rest.strip_prefix(" \u{b7} "))
                .unwrap_or(name),
        )
    }

    /// Name the run `name`; its label goes on carrying its start.
    pub fn rename(&mut self, name: &str) {
        let offset = Self::local_offset(self.timestamp);
        self.data.rename(name, offset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::{ContentDigest, ObjectRevision, SimulationPlanId};

    fn prepared_spec_run(spec: crate::state::SpecEntry) -> (SimulationRun, AnalysisInstanceId) {
        let task_id = AnalysisInstanceId::new();
        let snapshot = ContentDigest::from_bytes([0x71; 32]);
        let task = PreparedRunTaskReceipt::new(
            task_id,
            ObjectRevision::INITIAL,
            Vec::new(),
            2,
            ContentDigest::from_bytes([0x72; 32]),
        )
        .expect("task receipt");
        let receipt = PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
            source_domain: AnalysisResultSourceDomain::SimulationPlan,
            simulation_plan_id: Some(SimulationPlanId::new()),
            project_revision: ObjectRevision::INITIAL,
            prepared_snapshot_digest: snapshot,
            source_content_digest: ContentDigest::from_bytes([0x73; 32]),
            source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(
                ContentDigest::from_bytes([0x74; 32]),
            ),
            project_model_sources: Vec::new(),
            specifications: vec![PreparedSpecification::new(spec).expect("prepared spec")],
            specification_policy:
                rspice_results::specification::PreparedSpecificationPolicy::default(),
            tasks: vec![task],
        })
        .expect("prepared receipt");
        (SimulationRun::new_prepared(1, receipt), task_id)
    }

    #[test]
    fn add_analysis_assigns_unique_ids_when_converters_reuse_placeholder() {
        let mut run = SimulationRun::new(7);
        let stable_id = run.run_id;
        let dataset_id = run.dataset_id;
        let job_id = run.job_id;

        run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "TRAN"));
        run.add_analysis(AnalysisResult::new(1, AnalysisType::Ac, "AC"));

        let ids: Vec<_> = run.analyses.iter().map(|analysis| analysis.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(run.run_id, stable_id);
        assert_eq!(run.dataset_id, dataset_id);
        assert!(job_id.is_some());
        assert_eq!(run.job_id, job_id);
        assert_eq!(run.execution_target, Some(ExecutionTarget::current()));
        assert_eq!(run.lifecycle, SimulationRunLifecycle::Preparing);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn run_duration_is_independent_of_wall_clock_adjustments() {
        for wall_shift in [-86_400.0, 86_400.0] {
            let observed = crate::time_compat::Instant::now();
            let mut run = SimulationRun::new(9);
            run.timestamp += wall_shift;
            run.mark_running().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
            run.finish_lifecycle(SimulationRunLifecycle::Completed)
                .unwrap();
            assert!(
                run.elapsed_time >= 0.001,
                "wall clock jump erased elapsed time"
            );
            assert!(
                run.elapsed_time <= observed.elapsed().as_secs_f64(),
                "wall clock jump was counted as simulation time"
            );
        }
    }

    #[test]
    fn terminal_run_duration_is_immutable_on_duplicate_completion() {
        for terminal in [
            SimulationRunLifecycle::Completed,
            SimulationRunLifecycle::Failed,
            SimulationRunLifecycle::Aborted,
            SimulationRunLifecycle::Interrupted,
        ] {
            let mut run = SimulationRun::new(9);
            run.mark_running().unwrap();
            run.finish_lifecycle(terminal).unwrap();
            let sealed = run.elapsed_time.to_bits();
            run.timestamp -= 86_400.0;
            run.finish_lifecycle(terminal).unwrap();
            assert_eq!(run.elapsed_time.to_bits(), sealed, "{terminal:?}");
            assert_eq!(run.lifecycle, terminal);
            assert!(run.mark_running().is_err());
            assert_eq!(run.elapsed_time.to_bits(), sealed);
        }
    }

    #[test]
    fn invalid_restored_timing_does_not_mutate_the_live_run() {
        let mut run = SimulationRun::new(9);
        run.mark_running().unwrap();
        let started = run.elapsed_started_at;
        for invalid in [-0.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                run.restore_lifecycle(SimulationRunLifecycle::Completed, invalid)
                    .is_err()
            );
            assert_eq!(run.lifecycle, SimulationRunLifecycle::Running);
            assert_eq!(run.elapsed_time, 0.0);
            assert_eq!(run.elapsed_started_at, started);
        }
        run.restore_lifecycle(SimulationRunLifecycle::Running, 12.5)
            .unwrap();
        assert_eq!(run.lifecycle, SimulationRunLifecycle::Interrupted);
        assert_eq!(run.elapsed_time, 12.5);
        assert!(run.elapsed_started_at.is_none());
        run.finish_lifecycle(SimulationRunLifecycle::Interrupted)
            .unwrap();
        assert_eq!(run.elapsed_time, 12.5);
    }

    #[test]
    fn current_run_lifecycle_is_monotonic_and_seals_duration() {
        let mut run = SimulationRun::new(9);
        run.elapsed_started_at =
            Some(crate::time_compat::Instant::now() - std::time::Duration::from_millis(1));

        run.mark_running().expect("engine accepts the prepared run");
        run.mark_cancelling().expect("cancel request is retained");
        run.finish_lifecycle(SimulationRunLifecycle::Aborted)
            .expect("controller seals abort acknowledgement");

        assert_eq!(run.lifecycle, SimulationRunLifecycle::Aborted);
        assert!(run.elapsed_time > 0.0);
        assert!(
            run.mark_running().is_err(),
            "terminal lifecycle cannot be reopened"
        );
    }

    #[test]
    fn terminal_run_seals_verdict_against_frozen_specification() {
        let (mut run, task_id) = prepared_spec_run(crate::state::SpecEntry {
            measurement: "gain".to_owned(),
            expression: "param='gain'".to_owned(),
            min: Some(10.0),
            max: None,
            unit: "dB".to_owned(),
            scope: crate::state::SpecPointScope::AllPoints,
        });
        let snapshot = run
            .prepared_receipt()
            .expect("prepared receipt")
            .prepared_snapshot_digest();
        let analysis = AnalysisResult::new(1, AnalysisType::Ac, "AC")
            .with_measurements(vec![rspice_core::MeasureResult::success("gain", 9.5)])
            .with_provenance(
                AnalysisResultProvenance::new(
                    task_id,
                    ObjectRevision::INITIAL,
                    snapshot,
                    Vec::new(),
                )
                .expect("provenance"),
            );
        run.add_analysis(analysis);
        run.mark_running().expect("running");
        run.finish_lifecycle(SimulationRunLifecycle::Completed)
            .expect("terminal seal");

        let verdicts = run.specification_verdicts().expect("sealed verdicts");
        assert_eq!(verdicts.len(), 1);
        assert_eq!(
            verdicts[0].status(),
            SpecificationVerdictStatus::BoundFailure
        );
        assert_eq!(verdicts[0].worst_value(), Some(9.5));
        assert_eq!(verdicts[0].signed_margin(), Some(-0.5));
        assert_eq!(verdicts[0].source_instance_id(), Some(task_id));
    }

    #[test]
    fn an_imported_run_cannot_be_relabelled_without_execution_evidence() {
        let mut run = SimulationRun::new(10);
        run.lifecycle = SimulationRunLifecycle::Imported;

        assert!(run.mark_running().is_err());
        assert!(
            run.finish_lifecycle(SimulationRunLifecycle::Completed)
                .is_err()
        );
        assert_eq!(run.lifecycle, SimulationRunLifecycle::Imported);
    }

    #[test]
    fn same_kind_results_remain_attributable_to_exact_source_instances() {
        let first_id = AnalysisInstanceId::new();
        let second_id = AnalysisInstanceId::new();
        let snapshot = ContentDigest::from_bytes([0x5a; 32]);
        let mut run = SimulationRun::new(8);

        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Ac, "AC low band").with_provenance(
                AnalysisResultProvenance::new(
                    first_id,
                    ObjectRevision::INITIAL,
                    snapshot,
                    Vec::new(),
                )
                .expect("first provenance is valid"),
            ),
        );
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Ac, "AC high band").with_provenance(
                AnalysisResultProvenance::new(
                    second_id,
                    ObjectRevision::INITIAL,
                    snapshot,
                    vec![first_id],
                )
                .expect("second provenance is valid"),
            ),
        );

        assert_eq!(
            run.find_analysis(AnalysisType::Ac).unwrap().label,
            "AC low band"
        );
        assert_eq!(
            run.find_analysis_by_source_instance(first_id)
                .unwrap()
                .label,
            "AC low band"
        );
        assert_eq!(
            run.find_analysis_by_source_instance(second_id)
                .unwrap()
                .label,
            "AC high band"
        );
        assert_eq!(
            run.find_analysis_by_source_instance(second_id)
                .unwrap()
                .provenance
                .as_ref()
                .unwrap()
                .dependency_ids(),
            &[first_id]
        );
    }

    #[test]
    fn authored_source_selection_returns_the_final_expanded_point() {
        let authored = AnalysisInstanceId::new();
        let first_point = AnalysisInstanceId::new();
        let final_point = AnalysisInstanceId::new();
        let snapshot = ContentDigest::from_bytes([0x5b; 32]);
        let mut run = SimulationRun::new(9);
        for (label, execution_id) in [("OP point 1/2", first_point), ("OP point 2/2", final_point)]
        {
            run.add_analysis(
                AnalysisResult::new(1, AnalysisType::DcOp, label).with_provenance(
                    AnalysisResultProvenance::new_with_authored_source_domain(
                        AnalysisResultSourceDomain::SimulationPlan,
                        execution_id,
                        authored,
                        ObjectRevision::INITIAL,
                        snapshot,
                        Vec::new(),
                    )
                    .expect("expanded provenance is valid"),
                ),
            );
        }

        let selected = run
            .find_analysis_by_source_instance(authored)
            .expect("authored OP selection");
        assert_eq!(selected.label, "OP point 2/2");
        assert_eq!(
            selected.provenance.as_ref().unwrap().source_instance_id(),
            final_point
        );
    }
}
