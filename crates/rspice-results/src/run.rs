//! Authoritative retained run evidence, lifecycle and result ownership.
//!
//! Where a run executes, and the lifecycle it moves through from queued to
//! finished. The lifecycle is explicit because a queued re-run, a cancelled
//! run, and a failed run are all different things to the UI.

mod evidence_domain;
pub use evidence_domain::EvidenceDomain;

use std::collections::HashSet;

use crate::analysis_result::AnalysisResult;
use crate::analysis_type::AnalysisType;
use crate::provenance::{AnalysisResultPvtPoint, AnalysisResultSourceDomain};
use crate::result_digest::ResultDigestEncoding;
use crate::run_receipt::{PreparedRunReceipt, SimulationRunProvenance};
use crate::specification_verdict::{BlockingSpecifications, SpecificationVerdict};
use crate::waveform::RetainedWaveform;
use rspice_vocabulary::product::{
    AnalysisInstanceId, ContentDigest, DatasetId, JobId, RunId, SimulationCampaignId,
};
use rspice_vocabulary::run_log::RunLog;

/// How many of the specifications a run was judged by it does not meet, of
/// those that are neither waived nor only advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnmetSpecifications {
    /// Those that fail, or that the run gave nothing to judge by.
    pub failing: usize,
    /// Those the run was cut short of deciding, which have not failed.
    pub undecided: usize,
    pub of: usize,
}

impl UnmetSpecifications {
    /// Whether one of them fails; otherwise the run was cut short of deciding
    /// them, and nothing failed.
    #[must_use]
    pub fn fails(self) -> bool {
        self.failing > 0
    }

    /// What the run is said to have come to, after its number: `1 of 3
    /// specifications fails`, or `1 specification not decided` where none
    /// does.
    #[must_use]
    pub fn words(self) -> String {
        match (self.failing, self.of) {
            (0, _) => format!(
                "{} specification{} not decided",
                self.undecided,
                if self.undecided == 1 { "" } else { "s" }
            ),
            (1, 1) => "the specification fails".to_owned(),
            (2, 2) => "both specifications fail".to_owned(),
            (failing, of) if failing == of => format!("all {of} specifications fail"),
            (1, of) => format!("1 of {of} specifications fails"),
            (failing, of) => format!("{failing} of {of} specifications fail"),
        }
    }
}

/// Immutable membership of one run in a run of the enabled tests: which run
/// of tests it belongs to, and its place among them.
///
/// It groups the tests' own runs. It never replaces their run, job, dataset,
/// or prepared-snapshot identity.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationCampaignMembership {
    campaign_id: SimulationCampaignId,
    member_index: u32,
    member_count: u32,
}

impl SimulationCampaignMembership {
    pub fn new(
        campaign_id: SimulationCampaignId,
        member_index: u32,
        member_count: u32,
    ) -> Result<Self, String> {
        let membership = Self {
            campaign_id,
            member_index,
            member_count,
        };
        membership.validate()?;
        Ok(membership)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.member_index == 0 || self.member_index > self.member_count {
            return Err(format!(
                "simulation campaign member index {} is outside 1..={}",
                self.member_index, self.member_count
            ));
        }
        Ok(())
    }

    #[must_use]
    pub const fn campaign_id(&self) -> SimulationCampaignId {
        self.campaign_id
    }

    #[must_use]
    pub const fn member_index(&self) -> u32 {
        self.member_index
    }

    #[must_use]
    pub const fn member_count(&self) -> u32 {
        self.member_count
    }
}

/// Qualified execution runtime that owns a simulation job.
///
/// The target is retained with the run so Jobs, exported manifests, and
/// project reloads never infer execution provenance from the machine that is
/// currently viewing a historical result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionTarget {
    LocalDesktop,
    NativeMobile,
    BrowserWorker,
}

/// Authoritative lifecycle retained with a simulation run.
///
/// `Imported` is deliberately distinct from every native lifecycle: a
/// dataset read from a file does not say whether the solver that wrote it
/// completed, failed or was cancelled, so none is invented for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SimulationRunLifecycle {
    Imported,
    Preparing,
    Running,
    Cancelling,
    Completed,
    Failed,
    Aborted,
    /// The executor ownership boundary was lost before a terminal engine
    /// acknowledgement could be retained (for example, project reload or
    /// design-context replacement). This is terminal and never resumable.
    Interrupted,
}

impl SimulationRunLifecycle {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Aborted | Self::Interrupted
        )
    }
}

/// Stable identity for the exact execution currently owned by the runner.
/// Cancellation requests carry this pair so a delayed UI action cannot abort
/// a newer run that happens to be active when the request is processed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SimulationExecutionIdentity {
    pub job_id: JobId,
    pub run_id: RunId,
}

impl ExecutionTarget {
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self::BrowserWorker
        } else if cfg!(any(target_os = "android", target_os = "ios")) {
            Self::NativeMobile
        } else {
            Self::LocalDesktop
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LocalDesktop => "Local desktop engine",
            Self::NativeMobile => "Native mobile engine",
            Self::BrowserWorker => "Browser simulation worker",
        }
    }

    #[must_use]
    pub const fn runtime(self) -> &'static str {
        match self {
            Self::LocalDesktop => "native",
            Self::NativeMobile => "native-mobile",
            Self::BrowserWorker => "wasm-worker",
        }
    }
}

/// Whether retention pruning is allowed to discard a run.
///
/// A named classification rather than a flag: pruning reads it as a policy
/// decision. It is the reader's own: a run a test compares others against is
/// kept because the test names it, and is not classified for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunRetention {
    /// Ordinary history. The oldest of these is the first thing the retention
    /// limit discards.
    #[default]
    Pruneable,
    /// Pinned by the reader. Retention never discards one, so it cannot be
    /// lost to routine iteration.
    GoldenBaseline,
}

impl RunRetention {
    /// Whether retention must keep this run whatever the limit says.
    #[must_use]
    pub const fn is_pinned(&self) -> bool {
        matches!(self, Self::GoldenBaseline)
    }

    /// Whether retention may discard this run.
    #[must_use]
    pub const fn is_pruneable(&self) -> bool {
        !self.is_pinned()
    }
}

/// A simulation run containing multiple analysis results.
///
/// This represents a single invocation of the simulator, which may contain
/// multiple analyses (e.g., DC Op + Transient + AC in one run).
///
/// Follows Cadence Spectre PSF database conventions:
/// - Timestamped runs for identification
/// - Multiple analyses per run
/// - Retained in history for comparison
#[derive(Debug, Clone)]
pub struct SimulationRun<A = AnalysisResult> {
    /// Stable execution-job identity. Historical projects that predate job
    /// identity retain `None`; current dispatches always allocate one.
    pub job_id: Option<JobId>,
    /// Stable product identity. This survives project moves, history reorder,
    /// and save/reload; it is the authoritative reference for selections and
    /// dataset provenance.
    pub run_id: RunId,
    /// Stable identity of the result dataset assembled by this run. The
    /// dataset contains the run's analyses and becomes the immutable unit
    /// addressed by result documents, comparisons, and overlays after
    /// completion.
    pub dataset_id: DatasetId,
    /// Runtime that executed this run. `None` is an explicit legacy state,
    /// never permission to infer the target from the current platform.
    pub execution_target: Option<ExecutionTarget>,
    /// Persisted lifecycle evidence for this exact run. Current dispatches
    /// transition this value monotonically; migrated history is explicitly
    /// `Imported` rather than inferred from incomplete result vectors.
    pub lifecycle: SimulationRunLifecycle,
    /// Human-facing run sequence (monotonically increasing within a project).
    /// It is a label/order value, not persistent object identity.
    pub id: u64,
    /// Human-readable label: the run's name, with the date and time it
    /// started on the clock of the host that started it (e.g.,
    /// "Run 3 (21 Nov 2026, 1:04:01 PM)").
    pub label: String,
    /// Unix timestamp when run started
    pub timestamp: f64,
    /// All analysis results from this run
    pub analyses: Vec<A>,
    /// Durable run-level authority. `None` is a transient, unsealed run and
    /// must never be persisted as a legacy classification.
    provenance: Option<SimulationRunProvenance>,
    /// What retention may do with this run. Private because changing it
    /// changes what the project's limit is allowed to discard, and that policy
    /// is applied by the state rather than by whoever holds the run.
    retention: RunRetention,
    /// Observed elapsed duration of this run in seconds, sealed at completion.
    pub elapsed_time: f64,
    /// Whether all analyses in this run succeeded
    pub success: bool,
    /// Terminal judgments against the exact specification definitions sealed
    /// into this run. `None` is reserved for legacy history that never carried
    /// frozen specifications, or for a run that has not reached a terminal
    /// lifecycle yet.
    specification_verdicts: Option<Vec<SpecificationVerdict>>,
    /// How many of its specifications keep it from being accepted, counted
    /// with the verdicts.
    blocking_specifications: BlockingSpecifications,
    /// Its place in a run of the enabled tests, when it was one of them.
    campaign_membership: Option<SimulationCampaignMembership>,
    /// What the run said about itself and what the engines it drove said,
    /// in order. Kept from `Preparing` on, so a run that failed or was
    /// cancelled keeps its account of why. It is not result content: no
    /// digest or identity of the run reads it.
    pub log: RunLog,
    /// What the reader wrote about the run, as Assembler's History keeps a
    /// note per run. Not result content: no digest of the run reads it.
    pub note: String,
    /// How its results storage stopped the run, when it did: the volume
    /// holding the store filled, or the run reached its plan's storage
    /// budget, and the run kept the rows it had written. Saved with the run,
    /// so it reopens saying so. Not result content: no digest reads it.
    pub results_storage_stop: Option<ResultsStorageStop>,
    /// What the run set the engine to, recorded as it started: its
    /// temperatures, design variables, options and simulator. `None` for a
    /// run that recorded none. Not result content: no digest reads it.
    pub facts: Option<crate::run_facts::RunFacts>,
    /// The setup it ran: its test written out whole, the values its
    /// variables took and the design it ran. Written as it starts and kept
    /// when some of its tasks run again in it. `None` for a run no test made:
    /// a deck's, or an imported dataset. Not result content: no digest reads
    /// it.
    pub setup: Option<crate::run_setup::RunSetup>,
    /// Each time some of its tasks ran again in it, oldest first: which
    /// tasks, and when. Not result content: no digest reads it.
    pub reruns: Vec<RunRerun>,
    /// When each of its tasks that ended started and ended, in the order
    /// they ended: a task's time is a fact of its run, kept after later runs
    /// and after it ran again. Not result content: no digest reads it.
    pub task_times: Vec<TaskTime>,
}

/// When a task of a run started and ended, in seconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskTime {
    /// The prepared task, as its result's provenance names it.
    pub task: AnalysisInstanceId,
    pub started: f64,
    pub ended: f64,
}

/// Some of a run's tasks, run again in it with the design and the test as
/// they stood when it ran, their new results in place of the old.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRerun {
    /// When they started again and when the last of them ended, in seconds
    /// since the Unix epoch: what their results took is read from these.
    pub started: f64,
    pub ended: f64,
    /// The prepared tasks run again, in the order the run declares them.
    pub tasks: Vec<AnalysisInstanceId>,
}

/// A transient its results storage stopped: the volume holding the run's results store filled,
/// or the run's results reached its plan's storage budget, and the run kept the rows it had
/// written.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultsStorageStop {
    /// The analysis it stopped.
    pub analysis: String,
    /// The time of the last row kept.
    pub at: Option<f64>,
    /// The rows kept.
    pub rows: u64,
    /// The bytes they take in the store.
    pub bytes: u64,
    /// The bytes the volume had free when the run ended, where the host can say.
    pub free: Option<u64>,
    /// The folder holding the store.
    pub folder: String,
    /// The plan's storage budget, when it stopped the run rather than the volume.
    pub budget: Option<ResultsStorageBudget>,
    /// Why the store took none of the run, in its words, when it was not full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

impl ResultsStorageStop {
    /// What kept the store from keeping any of the run, in two words.
    #[must_use]
    pub fn unkept_cause(&self) -> &'static str {
        if self.refused.is_some() {
            "storage failed"
        } else {
            "storage full"
        }
    }

    /// Whether the store kept none of the run: it filled before the run's first row, and no
    /// plan budget stopped it.
    #[must_use]
    pub fn kept_nothing(&self) -> bool {
        self.rows == 0 && self.budget.is_none()
    }

    /// How the stopped analysis's segment ends, as its `END` says it.
    #[must_use]
    pub fn segment_end(&self) -> rspice_results_store::RunStatus {
        rspice_results_store::RunStatus::Stopped(if self.budget.is_some() {
            rspice_results_store::StopReason::StorageBudget
        } else {
            rspice_results_store::StopReason::DiskFull
        })
    }
}

/// The storage budget a run's plan set, which its results reached.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultsStorageBudget {
    /// The bytes the plan lets the run keep.
    pub budget: u64,
    /// The bytes the run's results store held, across its analyses, when it stopped.
    pub written: u64,
    /// The Run Set point the stopped analysis solved, as a results table names it.
    pub point: Option<String>,
}

impl<A> AsRef<SimulationRun<A>> for SimulationRun<A> {
    fn as_ref(&self) -> &SimulationRun<A> {
        self
    }
}

impl<A> AsMut<SimulationRun<A>> for SimulationRun<A> {
    fn as_mut(&mut self) -> &mut SimulationRun<A> {
        self
    }
}

/// A solve a run was to make and never made: the run was stopped, or
/// ended, before it.
#[derive(Debug, Clone, Copy)]
pub struct UnrunSolve<'a> {
    /// The analysis of the test it was to solve.
    pub analysis: AnalysisInstanceId,
    pub analysis_type: AnalysisType,
    /// The point it was to solve at, with the trial it was to draw.
    pub pvt_point: Option<&'a AnalysisResultPvtPoint>,
}

/// How many of the points a run was to solve it has solved: a trial drawn at
/// three temperatures is three points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointsRan {
    pub ran: usize,
    pub planned: usize,
    /// Whether the run has ended, so that the rest will not come.
    pub ended: bool,
}

impl<A> SimulationRun<A> {
    /// Change analysis storage while retaining all run identity and evidence.
    pub fn map_analyses<B>(self, map: impl FnMut(A) -> B) -> SimulationRun<B> {
        let Self {
            job_id,
            run_id,
            dataset_id,
            execution_target,
            lifecycle,
            id,
            label,
            timestamp,
            analyses,
            provenance,
            retention,
            elapsed_time,
            success,
            specification_verdicts,
            blocking_specifications,
            campaign_membership,
            log,
            note,
            results_storage_stop,
            facts,
            setup,
            reruns,
            task_times,
        } = self;
        SimulationRun {
            job_id,
            run_id,
            dataset_id,
            execution_target,
            lifecycle,
            id,
            label,
            timestamp,
            analyses: analyses.into_iter().map(map).collect(),
            provenance,
            retention,
            elapsed_time,
            success,
            specification_verdicts,
            blocking_specifications,
            campaign_membership,
            log,
            note,
            results_storage_stop,
            facts,
            setup,
            reruns,
            task_times,
        }
    }

    /// Create an unsealed run from persisted identity without a host clock or target.
    pub fn from_persisted_identity(
        run_number: u64,
        label: String,
        timestamp: f64,
        run_id: RunId,
        dataset_id: DatasetId,
        job_id: Option<JobId>,
        execution_target: Option<ExecutionTarget>,
    ) -> Self {
        Self {
            job_id,
            run_id,
            dataset_id,
            execution_target,
            lifecycle: SimulationRunLifecycle::Preparing,
            id: run_number,
            label,
            timestamp,
            analyses: Vec::new(),
            provenance: None,
            retention: RunRetention::Pruneable,
            elapsed_time: 0.0,
            success: true,
            specification_verdicts: None,
            blocking_specifications: BlockingSpecifications::default(),
            campaign_membership: None,
            log: RunLog::default(),
            note: String::new(),
            results_storage_stop: None,
            facts: None,
            setup: None,
            reruns: Vec::new(),
            task_times: Vec::new(),
        }
    }

    /// Digest the ordered retained analyses with the selected canonical encoding.
    /// Run addresses, timestamps and waveform presentation do not enter this identity.
    #[must_use]
    pub fn dataset_content_digest_with_encoding<W: AsRef<RetainedWaveform>>(
        &self,
        version: ResultDigestEncoding,
    ) -> ContentDigest
    where
        A: AsRef<AnalysisResult<W>>,
    {
        crate::result_digest::dataset_content_digest(
            self.analyses
                .iter()
                .map(AsRef::as_ref)
                .map(|analysis| (analysis.id, analysis.result_data_ref())),
            version,
        )
    }

    /// Create retained run evidence using the host-supplied timestamp and target.
    pub fn new(run_number: u64, timestamp: f64, execution_target: ExecutionTarget) -> Self {
        Self {
            job_id: Some(JobId::new()),
            run_id: RunId::new(),
            dataset_id: DatasetId::new(),
            execution_target: Some(execution_target),
            lifecycle: SimulationRunLifecycle::Preparing,
            id: run_number,
            label: format!("Run {run_number}"),
            timestamp,
            analyses: Vec::new(),
            provenance: None,
            retention: RunRetention::Pruneable,
            elapsed_time: 0.0,
            success: true,
            specification_verdicts: None,
            blocking_specifications: BlockingSpecifications::default(),
            campaign_membership: None,
            log: RunLog::default(),
            note: String::new(),
            results_storage_stop: None,
            facts: None,
            setup: None,
            reruns: Vec::new(),
            task_times: Vec::new(),
        }
    }

    #[must_use]
    pub fn campaign_membership(&self) -> Option<&SimulationCampaignMembership> {
        self.campaign_membership.as_ref()
    }

    pub fn set_campaign_membership(
        &mut self,
        membership: SimulationCampaignMembership,
    ) -> Result<(), String> {
        if self.campaign_membership.is_some() {
            return Err(format!(
                "simulation run {} already belongs to a campaign",
                self.id
            ));
        }
        membership.validate()?;
        self.campaign_membership = Some(membership);
        Ok(())
    }

    pub fn restore_campaign_membership(
        &mut self,
        membership: Option<SimulationCampaignMembership>,
    ) -> Result<(), String> {
        if let Some(membership) = &membership {
            membership.validate()?;
        }
        self.campaign_membership = membership;
        Ok(())
    }

    /// What retention may do with this run.
    #[must_use]
    pub fn retention(&self) -> RunRetention {
        self.retention
    }

    /// Reclassify the run for retention. Callers inside the state go through
    /// the application state coordinator, which resolves the run by its
    /// stable identity; project restore uses this directly because it is
    /// rebuilding the history rather than editing it.
    pub fn set_retention(&mut self, retention: RunRetention) {
        self.retention = retention;
    }

    /// Stable execution identity, available for current runs and absent for
    /// legacy records that predate job identity.
    #[must_use]
    pub fn execution_identity(&self) -> Option<SimulationExecutionIdentity> {
        self.job_id.map(|job_id| SimulationExecutionIdentity {
            job_id,
            run_id: self.run_id,
        })
    }

    /// Advance the non-terminal lifecycle after the execution engine accepts
    /// the first prepared task.
    pub fn mark_running(&mut self) -> Result<(), String> {
        self.transition_lifecycle(SimulationRunLifecycle::Running)
    }

    /// Record an identity-bound cancellation request while the engine
    /// acknowledges it.
    pub fn mark_cancelling(&mut self) -> Result<(), String> {
        self.transition_lifecycle(SimulationRunLifecycle::Cancelling)
    }

    /// When `task` started and ended, if it has ended in this run.
    #[must_use]
    pub fn task_time(&self, task: AnalysisInstanceId) -> Option<&TaskTime> {
        self.task_times.iter().find(|time| time.task == task)
    }

    /// Note when a task started and ended: a task that ran again keeps the
    /// time it took last, noted last.
    pub fn note_task_time(&mut self, time: TaskTime) {
        self.task_times.retain(|kept| kept.task != time.task);
        self.task_times.push(time);
    }

    /// Open an ended run to run some of its tasks again in it: it runs
    /// again, and its judgments are made again when it ends. Its results
    /// stay until the tasks run again replace them.
    pub fn reopen_to_run_again(&mut self) -> Result<(), String> {
        if !self.lifecycle.is_terminal() {
            return Err(format!(
                "simulation run {} has not ended, so none of its tasks can run again",
                self.id
            ));
        }
        self.lifecycle = SimulationRunLifecycle::Running;
        self.specification_verdicts = None;
        self.blocking_specifications = BlockingSpecifications::default();
        Ok(())
    }

    /// The solves the run was to make and has not finished, in the order it
    /// declares them: never started, stopped on the way, or solving still. A
    /// Monte Carlo run that ended itself once every yield was
    /// known missed none of its trials.
    #[must_use]
    pub fn unrun_solves<W: AsRef<RetainedWaveform>>(&self) -> Vec<UnrunSolve<'_>>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        let Some(receipt) = self.prepared_receipt() else {
            return Vec::new();
        };
        let ran: HashSet<_> = self
            .analyses
            .iter()
            .map(AsRef::as_ref)
            .filter(|analysis| !analysis.is_unfinished())
            .filter_map(AnalysisResult::provenance)
            .map(|provenance| provenance.source_instance_id())
            .collect();
        let enough = self
            .facts
            .as_ref()
            .is_some_and(|facts| facts.enough_trials.is_some());
        receipt
            .tasks()
            .iter()
            .filter(|task| !ran.contains(&task.instance_id()))
            .filter(|task| {
                !(enough
                    && task
                        .pvt_point()
                        .is_some_and(|point| point.trial().is_some()))
            })
            .map(|task| UnrunSolve {
                analysis: task.authored_instance_id(),
                analysis_type: task.result_analysis_type(),
                pvt_point: task.pvt_point(),
            })
            .collect()
    }

    /// How many of its points the run has solved, where it has not solved
    /// them all: every analysis it was to solve at a point has a result, be
    /// it a failed one.
    #[must_use]
    pub fn points_ran<W: AsRef<RetainedWaveform>>(&self) -> Option<PointsRan>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        let unrun: HashSet<_> = self
            .unrun_solves()
            .iter()
            .map(|solve| solve.pvt_point)
            .collect();
        if unrun.is_empty() {
            return None;
        }
        let planned: HashSet<_> = self
            .prepared_receipt()?
            .tasks()
            .iter()
            .map(|task| task.pvt_point())
            .collect();
        Some(PointsRan {
            ran: planned.len() - unrun.len(),
            planned: planned.len(),
            ended: self.lifecycle.is_terminal(),
        })
    }

    /// The run's own specifications judged over what it has solved, and what
    /// it has not.
    fn judge_specifications<W: AsRef<RetainedWaveform>>(
        &self,
        receipt: &PreparedRunReceipt,
    ) -> Vec<SpecificationVerdict>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        crate::specification_verdict::evaluate_specifications(
            receipt.specifications(),
            self.analyses.iter().map(AsRef::as_ref),
            &self.unrun_solves(),
        )
    }

    /// Seal a terminal lifecycle and its monotonic elapsed duration together.
    pub fn finish_lifecycle<W: AsRef<RetainedWaveform>>(
        &mut self,
        terminal: SimulationRunLifecycle,
        elapsed: impl FnOnce() -> Result<std::time::Duration, String>,
    ) -> Result<(), String>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        if !terminal.is_terminal() {
            return Err(format!("{terminal:?} is not a terminal run lifecycle"));
        }
        let verdicts = self
            .prepared_receipt()
            .map(|receipt| self.judge_specifications(receipt));
        if let Some(existing) = &self.specification_verdicts
            && Some(existing) != verdicts.as_ref()
        {
            return Err(format!(
                "simulation run {} terminal specification verdicts are immutable",
                self.id
            ));
        }
        // A repeated acknowledgement validates the immutable judgments but
        // cannot rewrite elapsed time or upgrade a legacy verdict record.
        if self.lifecycle.is_terminal() {
            return self.transition_lifecycle(terminal);
        }
        let elapsed = elapsed()?.as_secs_f64();
        self.transition_lifecycle(terminal)?;
        self.keep_verdicts(verdicts);
        self.elapsed_time = elapsed;
        Ok(())
    }

    pub fn validate_elapsed_time(elapsed: f64) -> Result<(), String> {
        if !elapsed.is_finite() || elapsed < 0.0 {
            return Err("run elapsed time must be finite and nonnegative".to_owned());
        }
        Ok(())
    }

    /// Restore timing evidence without claiming ownership of the old executor.
    /// Active records become interrupted; historical durations remain exact.
    pub fn restore_lifecycle(
        &mut self,
        lifecycle: SimulationRunLifecycle,
        elapsed: f64,
    ) -> Result<(), String> {
        Self::validate_elapsed_time(elapsed)?;
        self.lifecycle = match lifecycle {
            SimulationRunLifecycle::Preparing
            | SimulationRunLifecycle::Running
            | SimulationRunLifecycle::Cancelling => SimulationRunLifecycle::Interrupted,
            lifecycle => lifecycle,
        };
        self.elapsed_time = elapsed;
        Ok(())
    }

    fn transition_lifecycle(&mut self, next: SimulationRunLifecycle) -> Result<(), String> {
        use SimulationRunLifecycle as Lifecycle;

        let valid = self.lifecycle == next
            || matches!(
                (self.lifecycle, next),
                (
                    Lifecycle::Preparing,
                    Lifecycle::Running
                        | Lifecycle::Cancelling
                        | Lifecycle::Failed
                        | Lifecycle::Aborted
                        | Lifecycle::Interrupted
                ) | (
                    Lifecycle::Running,
                    Lifecycle::Cancelling
                        | Lifecycle::Completed
                        | Lifecycle::Failed
                        | Lifecycle::Aborted
                        | Lifecycle::Interrupted
                ) | (
                    Lifecycle::Cancelling,
                    Lifecycle::Completed
                        | Lifecycle::Failed
                        | Lifecycle::Aborted
                        | Lifecycle::Interrupted
                )
            );
        if !valid {
            return Err(format!(
                "simulation run {} cannot transition from {:?} to {:?}",
                self.id, self.lifecycle, next
            ));
        }
        self.lifecycle = next;
        Ok(())
    }

    pub fn new_prepared(
        run_number: u64,
        timestamp: f64,
        execution_target: ExecutionTarget,
        receipt: PreparedRunReceipt,
    ) -> Self {
        let mut run = Self::new(run_number, timestamp, execution_target);
        run.provenance = Some(SimulationRunProvenance::Prepared(Box::new(receipt)));
        run
    }

    /// Authoritative persisted classification for this run. Fresh fixture or
    /// UI-only runs remain `None` until dispatch or migration seals them.
    #[must_use]
    pub fn provenance(&self) -> Option<&SimulationRunProvenance> {
        self.provenance.as_ref()
    }

    /// Exact consumed-snapshot receipt for a current prepared run.
    #[must_use]
    pub fn prepared_receipt(&self) -> Option<&PreparedRunReceipt> {
        match self.provenance.as_ref() {
            Some(SimulationRunProvenance::Prepared(receipt)) => Some(receipt),
            None
            | Some(
                SimulationRunProvenance::LegacyUnattributed
                | SimulationRunProvenance::LegacyPreparedUnclassified,
            ) => None,
        }
    }

    /// Immutable terminal specification judgments, when this result era
    /// retained them.
    #[must_use]
    pub fn specification_verdicts(&self) -> Option<&[SpecificationVerdict]> {
        self.specification_verdicts.as_deref()
    }

    /// Whether the exact governed policy sealed with this run prevents the
    /// retained result from being accepted as satisfying its requirements.
    #[must_use]
    pub fn specification_acceptance_is_blocked(&self) -> bool {
        let Some(receipt) = self.prepared_receipt() else {
            return false;
        };
        if self.specification_verdicts.is_none() {
            return !receipt.specifications().is_empty();
        }
        self.blocking_specifications.any()
    }

    /// The specifications this run does not meet, where it ran to its end and
    /// there are any. A run that was stopped is not held to what it had no
    /// time to measure.
    #[must_use]
    pub fn unmet_specifications(&self) -> Option<UnmetSpecifications> {
        let ran = matches!(
            self.lifecycle,
            SimulationRunLifecycle::Completed | SimulationRunLifecycle::Failed
        );
        let verdicts = self.specification_verdicts().filter(|_| ran)?;
        let BlockingSpecifications { failing, undecided } = self.blocking_specifications;
        self.blocking_specifications
            .any()
            .then_some(UnmetSpecifications {
                failing,
                undecided,
                of: verdicts.len(),
            })
    }

    /// Keep `verdicts` with how many of them keep the run from being accepted.
    fn keep_verdicts<W: AsRef<RetainedWaveform>>(
        &mut self,
        verdicts: Option<Vec<SpecificationVerdict>>,
    ) where
        A: AsRef<AnalysisResult<W>>,
    {
        self.blocking_specifications = match (self.prepared_receipt(), &verdicts) {
            (Some(receipt), Some(verdicts)) => {
                crate::specification_verdict::blocking_specifications(
                    receipt.specifications(),
                    receipt.specification_policy().policy(),
                    verdicts,
                    self.analyses.iter().map(AsRef::as_ref),
                    &self.unrun_solves(),
                )
            }
            _ => BlockingSpecifications::default(),
        };
        self.specification_verdicts = verdicts;
    }

    /// Restore terminal judgments and prove them against the frozen receipt
    /// and retained analysis evidence instead of trusting serialized labels.
    pub fn restore_specification_verdicts<W: AsRef<RetainedWaveform>>(
        &mut self,
        verdicts: Option<Vec<SpecificationVerdict>>,
    ) -> Result<(), String>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        if !self.lifecycle.is_terminal() {
            if verdicts.is_some() {
                return Err(format!(
                    "non-terminal simulation run {} cannot carry specification verdicts",
                    self.id
                ));
            }
            self.keep_verdicts(None);
            return Ok(());
        }
        let Some(receipt) = self.prepared_receipt() else {
            if verdicts.is_some() {
                return Err(format!(
                    "legacy simulation run {} cannot claim current specification verdicts",
                    self.id
                ));
            }
            self.keep_verdicts(None);
            return Ok(());
        };
        if verdicts.is_none() && receipt.specifications().is_empty() {
            // Prepared histories written before frozen specifications existed
            // carry no requirement rows and make no reconstructed claim.
            self.keep_verdicts(None);
            return Ok(());
        }
        let expected = self.judge_specifications(receipt);
        let verdicts = verdicts.ok_or_else(|| {
            format!(
                "simulation run {} has frozen specifications but no terminal verdicts",
                self.id
            )
        })?;
        if verdicts != expected {
            return Err(format!(
                "simulation run {} specification verdicts do not match its frozen requirements and retained evidence",
                self.id
            ));
        }
        self.keep_verdicts(Some(verdicts));
        Ok(())
    }

    /// Seal the deterministic missing/partial judgments created when a saved
    /// in-flight run is restored as interrupted. This is the sole migration
    /// path allowed to synthesize a current verdict from an absent field.
    pub fn seal_interrupted_specification_verdicts<W: AsRef<RetainedWaveform>>(
        &mut self,
    ) -> Result<(), String>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        if self.lifecycle != SimulationRunLifecycle::Interrupted
            || self.specification_verdicts.is_some()
        {
            return Err(format!(
                "simulation run {} is not an unsealed interrupted run",
                self.id
            ));
        }
        let receipt = self.prepared_receipt().ok_or_else(|| {
            format!(
                "interrupted simulation run {} has no prepared-run authority",
                self.id
            )
        })?;
        let verdicts = self.judge_specifications(receipt);
        self.keep_verdicts(Some(verdicts));
        Ok(())
    }

    /// Restore an explicit persisted classification without inferring it from
    /// the current result vector. Reserved for versioned project migration.
    pub fn restore_provenance<W: AsRef<RetainedWaveform>>(
        &mut self,
        provenance: SimulationRunProvenance,
    ) -> Result<(), String>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        if self.provenance.is_some() {
            return Err(format!(
                "simulation run {} already has authoritative provenance",
                self.id
            ));
        }
        Self::validate_provenance_against_results::<W>(&provenance, &self.analyses)?;
        self.provenance = Some(provenance);
        Ok(())
    }

    /// Validate that retained results are an exact ordered prefix of the
    /// authoritative receipt. Aborted and partial runs may omit the remaining
    /// suffix; they may not rewrite or reorder completed task identity.
    pub fn validate_provenance<W: AsRef<RetainedWaveform>>(&self) -> Result<(), String>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        if let Some(membership) = &self.campaign_membership {
            membership.validate()?;
        }
        let provenance = self.provenance.as_ref().ok_or_else(|| {
            format!(
                "simulation run {} is unsealed and has no authoritative provenance",
                self.id
            )
        })?;
        Self::validate_provenance_against_results::<W>(provenance, &self.analyses)
    }

    fn validate_provenance_against_results<W: AsRef<RetainedWaveform>>(
        provenance: &SimulationRunProvenance,
        analyses: &[A],
    ) -> Result<(), String>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        match provenance {
            SimulationRunProvenance::LegacyUnattributed => {
                if analyses
                    .iter()
                    .any(|analysis| analysis.as_ref().provenance.is_some())
                {
                    return Err(
                        "legacy-unattributed run contains prepared analysis provenance".to_owned(),
                    );
                }
            }
            SimulationRunProvenance::LegacyPreparedUnclassified => {
                if analyses.iter().any(|analysis| {
                    analysis
                        .as_ref()
                        .provenance
                        .as_ref()
                        .is_none_or(|provenance| {
                            provenance.source_domain()
                                != AnalysisResultSourceDomain::LegacyUnclassified
                        })
                }) {
                    return Err(
                        "legacy prepared-unclassified run has missing or classified analysis provenance"
                            .to_owned(),
                    );
                }
            }
            SimulationRunProvenance::Prepared(receipt) => {
                receipt.validate_result_prefix(analyses.iter().map(AsRef::as_ref))?;
            }
        }
        Ok(())
    }

    /// The devices an SOA limit warned or failed on in this run, canonical, for
    /// an exact project revision.
    pub fn soa_violation_context<W: AsRef<RetainedWaveform>>(
        &self,
        project_revision: rspice_vocabulary::product::ObjectRevision,
    ) -> Option<(rspice_vocabulary::product::ContentDigest, Vec<String>)>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        let receipt = self.prepared_receipt()?;
        if receipt.project_revision() != project_revision {
            return None;
        }
        let mut devices = self
            .analyses
            .iter()
            .flat_map(|analysis| &analysis.as_ref().checks.soa)
            .filter(|rule| rule.verdict.is_against())
            .map(|rule| rule.device_id.clone())
            .collect::<Vec<_>>();
        devices.sort();
        devices.dedup();
        (!devices.is_empty()).then(|| (receipt.source_content_digest(), devices))
    }

    /// Add an analysis result to this run
    pub fn add_analysis<W: AsRef<RetainedWaveform>>(&mut self, mut analysis: A)
    where
        A: AsRef<AnalysisResult<W>> + AsMut<AnalysisResult<W>>,
    {
        let data = analysis.as_mut();
        if data.id == 0
            || self
                .analyses
                .iter()
                .any(|existing| existing.as_ref().id == data.id)
        {
            data.id = self.next_available_analysis_id::<W>();
        }
        if !data.success {
            self.success = false;
        }
        self.share_draws_with_earlier(data);
        self.analyses.push(analysis);
    }

    /// Let `analysis` share the quantity table of what its trial drew with
    /// the run's last analysis that holds one, and its row where it drew the
    /// same: the analyses of one trial drew one circuit, and the trials of a
    /// run the same quantities.
    pub fn share_draws_with_earlier<W: AsRef<RetainedWaveform>>(
        &self,
        analysis: &mut AnalysisResult<W>,
    ) where
        A: AsRef<AnalysisResult<W>>,
    {
        let Some(draws) = analysis.monte_carlo_draws.as_mut() else {
            return;
        };
        if let Some(earlier) = self
            .analyses
            .iter()
            .rev()
            .find_map(|earlier| earlier.as_ref().monte_carlo_draws.as_ref())
        {
            draws.share_values_with(earlier);
        }
    }

    pub fn next_available_analysis_id<W: AsRef<RetainedWaveform>>(&self) -> u64
    where
        A: AsRef<AnalysisResult<W>>,
    {
        let mut next_id = self
            .analyses
            .iter()
            .map(|analysis| analysis.as_ref().id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .expect("analysis id space exhausted");
        while self
            .analyses
            .iter()
            .any(|analysis| analysis.as_ref().id == next_id)
        {
            next_id = next_id.checked_add(1).expect("analysis id space exhausted");
        }
        next_id
    }

    /// The deck the run ran: its file by the whole path, or the name of a
    /// deck the project keeps as text. `None` for a test's run, an imported
    /// one, and one that did not record it.
    #[must_use]
    pub fn deck(&self) -> Option<&str> {
        let deck = self.facts.as_ref()?.deck.as_str();
        (!deck.is_empty()).then_some(deck)
    }

    /// The name of the deck the run ran, as lists give it: its file's, or
    /// the one the project keeps its text under.
    #[must_use]
    pub fn deck_name(&self) -> Option<&str> {
        self.deck().map(deck_file_name)
    }

    /// The result of one task of this run, by the identity the task ran
    /// under: one point of an analysis that solved several.
    pub fn find_analysis_by_execution<W>(
        &self,
        source_instance_id: AnalysisInstanceId,
    ) -> Option<&A>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        self.analyses.iter().find(|analysis| {
            analysis
                .as_ref()
                .provenance
                .as_ref()
                .is_some_and(|provenance| provenance.source_instance_id() == source_instance_id)
        })
    }

    /// Every result of the analysis its test holds under this identity, one
    /// per point it solved, in the order they ran.
    pub fn analyses_by_authored_instance<W>(
        &self,
        authored_instance_id: AnalysisInstanceId,
    ) -> impl DoubleEndedIterator<Item = &A>
    where
        A: AsRef<AnalysisResult<W>>,
    {
        self.analyses.iter().filter(move |analysis| {
            analysis
                .as_ref()
                .provenance
                .as_ref()
                .is_some_and(|provenance| {
                    provenance.authored_source_instance_id() == authored_instance_id
                })
        })
    }

    /// Label the run with the date and time it started on the host's clock,
    /// `utc_offset_seconds` east of UTC: `Run 3 (21 Nov 2026, 1:04:01 PM)`.
    ///
    /// The zone is the host's to know, so a run is labelled `Run 3` until the
    /// host says it. A start the clock cannot place leaves the label as is.
    #[must_use]
    pub fn with_local_start_label(mut self, utc_offset_seconds: i32) -> Self {
        let name = format!("Run {}", self.id);
        self.rename(&name, utc_offset_seconds);
        self
    }

    /// The date and time the run started on the host's clock,
    /// `utc_offset_seconds` east of UTC: `21 Nov 2026, 1:04:01 PM`. `None`
    /// for a start the clock cannot place.
    #[must_use]
    pub fn local_start_stamp(&self, utc_offset_seconds: i32) -> Option<String> {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        if !(self.timestamp.is_finite() && self.timestamp >= 0.0) {
            return None;
        }
        let local = (self.timestamp as i64).saturating_add(i64::from(utc_offset_seconds));
        let (year, month, day) = civil_from_unix_days(local.div_euclid(86_400));
        let of_day = local.rem_euclid(86_400);
        let (hours, minutes, seconds) = (of_day / 3_600, of_day / 60 % 60, of_day % 60);
        let hour_12 = match hours % 12 {
            0 => 12,
            hour => hour,
        };
        let meridiem = if hours < 12 { "AM" } else { "PM" };
        Some(format!(
            "{day} {} {year}, {hour_12}:{minutes:02}:{seconds:02} {meridiem}",
            MONTHS[usize::from(month - 1)]
        ))
    }

    /// The name the run's label gives it, without the start it carries.
    #[must_use]
    pub fn name(&self, utc_offset_seconds: i32) -> &str {
        self.local_start_stamp(utc_offset_seconds)
            .and_then(|stamp| {
                self.label
                    .strip_suffix(&format!(" ({stamp})"))
                    .map(str::len)
            })
            .map_or(self.label.as_str(), |len| &self.label[..len])
    }

    /// Name the run `name`; its label goes on carrying the start.
    pub fn rename(&mut self, name: &str, utc_offset_seconds: i32) {
        let name = name.trim();
        self.label = match self.local_start_stamp(utc_offset_seconds) {
            Some(stamp) => format!("{name} ({stamp})"),
            None => name.to_owned(),
        };
    }
}

/// The file's name in `deck`, a whole path written on any system; a deck kept
/// under a name of its own has it whole, whatever it is written with.
#[must_use]
pub fn deck_file_name(deck: &str) -> &str {
    let whole_path = deck.starts_with(['/', '\\']) || deck.as_bytes().get(1) == Some(&b':');
    if !whole_path {
        return deck;
    }
    deck.rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(deck)
}

/// The proleptic Gregorian `(year, month, day)` of a day count since
/// 1970-01-01, by Howard Hinnant's civil-from-days algorithm.
fn civil_from_unix_days(days: i64) -> (i64, u8, u8) {
    const ERA_DAYS: i64 = 146_097;
    let shifted = days.rem_euclid(ERA_DAYS) + 719_468;
    let era = days.div_euclid(ERA_DAYS) + shifted.div_euclid(ERA_DAYS);
    let day_of_era = shifted.rem_euclid(ERA_DAYS);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = era * 400 + year_of_era + i64::from(month <= 2);
    (year, month as u8, day as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_labelled_with_its_start_on_the_hosts_clock() {
        // Friday 16 October 2026, 13:04:01 UTC.
        let started = 1_792_155_841.0;
        let run: SimulationRun = SimulationRun::new(3, started, ExecutionTarget::LocalDesktop);
        assert_eq!(run.label, "Run 3", "the zone is the host's to say");
        assert_eq!(
            run.clone().with_local_start_label(0).label,
            "Run 3 (16 Oct 2026, 1:04:01 PM)"
        );
        assert_eq!(
            run.clone().with_local_start_label(-7 * 3_600).label,
            "Run 3 (16 Oct 2026, 6:04:01 AM)"
        );
        assert_eq!(
            run.with_local_start_label(11 * 3_600).label,
            "Run 3 (17 Oct 2026, 12:04:01 AM)",
            "east of UTC the run started the next day"
        );
    }

    #[test]
    fn a_renamed_run_keeps_the_start_its_label_carries() {
        let mut run: SimulationRun =
            SimulationRun::new(3, 1_792_155_841.0, ExecutionTarget::LocalDesktop)
                .with_local_start_label(0);
        assert_eq!(run.name(0), "Run 3");
        run.rename("  Corner sweep ", 0);
        assert_eq!(run.label, "Corner sweep (16 Oct 2026, 1:04:01 PM)");
        assert_eq!(run.name(0), "Corner sweep");
        run.timestamp = f64::NAN;
        run.rename("Unplaced", 0);
        assert_eq!(run.label, "Unplaced", "a start the clock cannot place");
    }
}
