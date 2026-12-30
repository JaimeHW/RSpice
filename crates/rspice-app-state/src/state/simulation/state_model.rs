//! Application composition of execution, retained evidence, source and viewer state.

use super::*;
use crate::product::{DatasetId, RunId};
use rspice_formats::project_results::LeftOutRun;

/// Coordinates operations that cross simulation state owners.
#[derive(Debug, Clone, Default)]
pub struct SimulationState {
    pub execution: SimulationExecutionState,
    pub retained: RetainedSimulationState,
    pub source: SimulationSourceState,
    pub view: SimulationViewState,
}

/// Runtime run requests, cancellation identity and observed controller progress.
#[derive(Debug, Clone, Default)]
pub struct SimulationExecutionState {
    /// Whether a simulation is currently running
    pub is_running: bool,

    /// Flag to trigger simulation from menu (toolbar watches this)
    /// When set to true, toolbar will start simulation and reset to false
    pub trigger_simulation: bool,

    /// Flag to trigger simulation abort from stop button
    /// When set to true, SimulationController will call runner.abort() and reset to false
    pub trigger_abort: bool,

    /// Stable identity of the run currently owned by the execution engine.
    /// Runtime-only; project history persists identity on the run itself.
    pub active_execution: Option<SimulationExecutionIdentity>,

    /// Identity-bound cancellation request awaiting controller processing.
    /// This prevents a delayed stop action from cancelling a replacement run.
    pub abort_request: Option<SimulationExecutionIdentity>,

    /// An optimization is preparing its next candidate: it goes on, though no
    /// run of it does, and is stopped as a run is.
    pub preparing_candidate: bool,

    /// Which workflow requested the next simulation start.
    pub run_intent: SimulationRunIntent,

    /// Current simulation progress (0.0 to 1.0)
    pub progress: f64,

    /// Status message
    pub status: String,

    /// The fraction of the running task the engine reports done, while it reports one.
    pub reported_progress: Option<f64>,

    /// What the running task is doing, in the reader's words, while the engine names its stage:
    /// "Preparing 1,048,576 devices", "DC operating point", "Transient t = 5.2 ns of 10 ns · 52%".
    pub phase: Option<String>,

    /// The span of time the running transient fills, from where its result starts to its stop
    /// time: the X frame an unzoomed strip of it shows while it runs.
    pub live_window: Option<(f64, f64)>,

    /// What the running transient's live plot leaves out, when it leaves something out.
    pub live_preview_note: Option<String>,

    /// The running run waits for room on the drive its results go to, which came down to the
    /// reserve: what the drive has free and the reserve. `None` while it writes.
    pub disk_paused: Option<rspice_simulation::execution::run_disk::DiskPause>,

    /// The reader asked the run paused for disk space to look at its drive again and write on,
    /// for the controller to do.
    pub resume_disk_pause: bool,

    /// Where a run of several tasks stands, while one of them runs.
    pub task_progress: Option<TaskProgress>,

    /// Every task of the latest run that has started, in the order the run
    /// declares them, with when it started and finished: kept until the
    /// next run starts. Several solve at once; each result enters the run in
    /// that order, whatever order they finish in.
    pub started_tasks: Vec<StartedTask>,

    /// The runs waiting for the running one to end, first to start first.
    pub queued_runs: Vec<QueuedRun>,

    /// The tests whose runs wait to start, first to start first: the
    /// enabled tests the running ones have not reached yet, then the tests
    /// of the runs waiting behind them. A deck's run names no test.
    pub queued_tests: Vec<crate::product::SimulationPlanId>,

    /// A waiting run the reader asked to remove, by its place in the queue's
    /// numbering ([`QueuedRun::ticket`]), for the controller to take out.
    pub cancel_queued_run: Option<u64>,

    /// Tasks of an ended run the reader asked to run again, for the
    /// controller to start.
    pub run_again: Option<RunAgainRequest>,

    /// The tasks the running run planned when it started, in its order: what
    /// each task that has not finished will solve. Empty while nothing runs.
    pub planned_tasks: Vec<PlannedTask>,

    /// The last run that ended, and the test and project it ran against.
    pub ended: Option<RunEnded>,
}

/// A task of the latest run that has started: which one, when, and when it
/// finished or was stopped, if it has. A finished task waits for the tasks declared before
/// it, so its result enters the run in declared order.
#[derive(Debug, Clone, PartialEq)]
pub struct StartedTask {
    /// The prepared task, as its result's provenance names it.
    pub instance: crate::product::AnalysisInstanceId,
    /// When it started, in Unix seconds, as a result's timestamp says time.
    pub started: f64,
    /// When it finished, in Unix seconds; `None` while it solves.
    pub finished: Option<f64>,
    /// The share of it its own engine reports done (0 to 1), while it
    /// solves: `None` for an analysis that states no share, such as an
    /// operating point, before its engine has said, and once it finished.
    pub progress: Option<f64>,
}

/// A run waiting for the running one to end: prepared when Run was pressed,
/// so it runs the design and the test as they stood then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRun {
    /// Its place in the order runs were queued, which names it while it
    /// waits: it has no run number until it starts.
    pub ticket: u64,
    /// The test it runs, or the deck; a campaign's name for a campaign.
    pub name: String,
    /// How many tasks it holds.
    pub tasks: usize,
}

/// Some tasks of an ended run to run again, without editing its test: one
/// task, or every task of it that failed or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunAgainRequest {
    /// The run.
    pub run: RunId,
    /// The tasks, as its record names them.
    pub tasks: Vec<crate::product::AnalysisInstanceId>,
    /// What they are, as the run's log says it runs them again:
    /// `point 017` or `3 failed points`.
    pub words: String,
    /// The one point asked for, as its corner reads: `TT, 27 °C, r = 1k`.
    /// A run of it alone is named by it, and one of several tasks by
    /// [`Self::words`].
    pub point: Option<String>,
}

/// A run that ended, by its number, with the test it ran at the revision the
/// test stood at when it ended, and the project's revision then. While both
/// still stand, the run chip says how that run ended rather than what the
/// next Run would run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunEnded {
    pub run: u64,
    /// No test for a deck's run, or for a run of a test no longer open.
    pub test: Option<(
        crate::product::SimulationPlanId,
        crate::product::ObjectRevision,
    )>,
    pub project: u64,
}

/// The runs the limit on kept runs dropped as another run started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedRuns {
    /// The test they were runs of; none for runs that belong to no test.
    pub test: Option<crate::product::SimulationPlanId>,
    /// How many runs of it are kept.
    pub limit: usize,
    /// Their names, oldest first.
    pub names: Vec<String>,
}

/// Retained run evidence, imported checkpoints and retention policy.
#[derive(Debug, Clone, Default)]
pub struct RetainedSimulationState {
    /// Atomically replaced yield population and the run that produced it.
    pub yield_evidence: YieldEvidence,

    /// The selected run's verification sheet and checks.
    pub verification: super::state_impl::VerificationMemo,

    /// What the selected run gives the outputs its test gained after it ran.
    pub late_outputs: super::LateOutputs,

    /// Whether each kept run of the open test still computes what a run of
    /// it would now.
    pub kept_setups: super::KeptSetups,

    /// Simulation run history (newest first, limited to
    /// [`Self::retained_dataset_limit`])
    pub runs: crate::state::RunHistory,

    /// What the limit on kept runs dropped that the Console has not said
    /// yet. Never saved.
    pub dropped_by_limit: Vec<DroppedRuns>,

    /// The runs of the project's file that could not be read, each as the
    /// file wrote it. They are in no list of runs, and every save takes them
    /// along until the reader clears the history.
    pub left_out_runs: Vec<LeftOutRun>,

    /// The records of [`Self::left_out_runs`] cleared since the project
    /// opened, restorable with [`Self::deleted_runs`]. Never saved.
    pub deleted_left_out_runs: Vec<LeftOutRun>,

    /// The runs deleted or cleared from the history since the project
    /// opened, each with its samples: restorable until the project closes,
    /// which empties it with the rest of the state. Never saved.
    pub deleted_runs: Vec<SimulationRun>,

    /// The executed decks of the runs in [`Self::deleted_runs`], so a run
    /// restored comes back with the deck it ran. Never saved.
    pub deleted_decks: Vec<ExecutedDeck>,

    /// Imported resume inputs, preserved independently of dataset pruning.
    pub imported_transient_checkpoints:
        rspice_results::transient_checkpoint::TransientCheckpointLibrary,

    /// The exact deck every point of a recent run executed.
    ///
    /// Persisted alongside run history and bounded independently. Readers verify
    /// the retained bytes against the run's prepared source digest. See
    /// [`ExecutedDeckArchive`].
    pub executed_decks: ExecutedDeckArchive,

    /// How many datasets a test keeps before its oldest unpinned one is
    /// discarded, and how many the runs that belong to no test keep.
    ///
    /// `None` means [`Self::preferred_dataset_limit`]. This is a real limit
    /// that silently destroyed work before it was surfaced: a project that
    /// ran twenty-one times lost its first dataset with no warning and no way
    /// to ask for more. Saying the number, and letting the reader raise it, is
    /// the difference between a retention policy and data loss.
    pub retained_dataset_limit: Option<usize>,

    /// The project's own cap on one run's disk, as it is typed in the Save
    /// panel's Storage section. `None` means "Disk per run" in Preferences,
    /// which may be no cap.
    pub disk_per_run_bytes: Option<u64>,

    /// What a project that names no limit keeps: "Runs kept" in Preferences.
    /// Set from there at each dispatch and never saved with the project;
    /// `None` until the first dispatch, which reads as the shipped default.
    pub preferred_dataset_limit: Option<usize>,

    /// Last allocated display sequence; zero before the first run. The legacy
    /// field name is retained, but allocation increments it before assigning.
    pub next_run_id: u64,

    /// The datasets the project's saved result documents read, and those of
    /// the runs its tests compare others against. Pruning never discards
    /// their runs, whatever the limit. Runtime only: the model restates it
    /// before anything that may prune.
    pub datasets_in_use: std::collections::HashSet<DatasetId>,
}

/// Working netlist buffer and its schematic cross-probe mapping.
#[derive(Debug, Clone, Default)]
pub struct SimulationSourceState {
    /// The text the Netlist page shows: the deck, an include or a
    /// netlist it only reads. Every write gives it a new revision.
    pub netlist_content: crate::state::RevisedText,

    /// Cross-probing mapping between schematic grid points and SPICE net names
    /// Populated during netlist generation, used for probe mode
    pub cross_probe: CrossProbeMapping,

    /// The file of the deck the latest manual run read, which names the
    /// lines its findings point at.
    pub manual_deck_path: Option<std::path::PathBuf>,
}

/// Displayed waveforms, probe lookup and result selection.
/// Selection and overlay IDs retain their existing project persistence policy.
#[derive(Debug, Clone, Default)]
pub struct SimulationViewState {
    /// Waveform data for display
    pub waveforms: Vec<RetainedTrace>,

    /// Data version counter - incremented whenever waveforms change.
    /// Used by the waveform viewer to detect when to reload traces.
    pub data_version: u64,

    /// Mapping from netlist node names (N001, N002) to waveform indices
    /// Populated after simulation to enable accurate probing
    pub node_to_waveform: HashMap<String, usize>,

    /// The node selected as ground reference (0V)
    /// When probing this node, we show a message that it's the ground reference
    pub ground_node: Option<String>,

    /// The run the pages show, by its identity.
    pub shown: super::shown_run::ShownRun,

    /// The analysis the pages show, by its place in that run.
    pub active_analysis_idx: Option<usize>,

    /// Stable dataset IDs overlaid onto the active dataset in result viewers.
    ///
    /// Overlay grammar: *signal owns hue, run owns weight* — a signal keeps
    /// one trace color across every run; the active run draws at full
    /// strength and overlaid runs at reduced alpha/stroke. IDs that leave
    /// the history are pruned automatically.
    pub overlay_dataset_ids: Vec<DatasetId>,

    /// Signals of other runs the reader plotted one by one over the shown
    /// run. Those of a run that leaves the history go with it, and those of
    /// the shown run itself wait until another is shown.
    pub overlaid_signals: rspice_results::result_presentation::OverlaidSignals,

    /// How many runs of the shown run's plan just before it are drawn
    /// behind it, at an overlay's weight, as ADS's History and EZwave's
    /// keep-previous setting draw them. Zero draws none. Runtime: the
    /// reader's setting for the session.
    pub overlay_previous: usize,
}

impl SimulationState {
    /// Canonical devices with retained SOA warning/violation evidence in the
    /// active run. This is the sole authority for OP `Violations only`.
    pub fn active_soa_violation_context(
        &self,
        project_revision: crate::product::ObjectRevision,
    ) -> Option<(crate::product::ContentDigest, Vec<String>)> {
        self.active_run()?.soa_violation_context(project_revision)
    }
}

impl SimulationExecutionState {
    /// Whether an execution still owns mutable simulation state.
    ///
    /// `is_running` is the runner's instantaneous worker activity and can
    /// become false before the controller has polled and sealed its result.
    /// Product controls must therefore treat the stable execution identity as
    /// authoritative and retain the legacy flag only as a fail-safe fallback.
    #[must_use]
    pub fn has_active_execution(&self) -> bool {
        self.active_execution.is_some() || self.is_running
    }

    pub fn request_simulate_run_set(&mut self) {
        self.run_intent = SimulationRunIntent::SimulateRunSet;
        self.trigger_simulation = true;
    }

    pub fn request_manual_deck_run(&mut self) {
        self.run_intent = SimulationRunIntent::ManualDeck;
        self.trigger_simulation = true;
    }
}

impl RetainedSimulationState {
    #[must_use]
    pub fn yield_provenance(&self) -> Option<YieldAnalysisProvenance> {
        self.yield_evidence.provenance()
    }

    /// Yield evidence for one exact immutable dataset, if that dataset is the
    /// authority recorded when the evidence was calculated.
    #[must_use]
    pub fn yield_results_for_dataset(&self, dataset_id: DatasetId) -> Option<&[YieldResult]> {
        self.runs
            .iter()
            .find(|run| run.dataset_id == dataset_id)
            .and_then(|run| self.yield_evidence.for_run_ids(run.run_id, run.dataset_id))
    }

    /// Look up a run by its legacy display sequence.
    ///
    /// New persistence and cross-object references must use
    /// [`Self::run_by_stable_id`]. This sequence lookup remains while runner
    /// internals migrate independently from customer-visible history.
    pub fn run_by_sequence(&self, run_sequence: u64) -> Option<&SimulationRun> {
        self.runs.iter().find(|run| run.id == run_sequence)
    }

    /// Look up a mutable run by its legacy display sequence.
    pub fn run_by_sequence_mut(&mut self, run_sequence: u64) -> Option<&mut SimulationRun> {
        self.runs.iter_mut().find(|run| run.id == run_sequence)
    }

    /// Why a run this session no longer holds cannot be opened.
    ///
    /// One sentence for one condition, wherever it is asked — the notice
    /// centre's offer and a console row's anchor name the same run the same
    /// way, so they must refuse it the same way too.
    pub fn retired_run_message(run_sequence: u64) -> String {
        format!(
            "Run {run_sequence} is no longer retained in this session, so it could not be opened \
             in Results."
        )
    }

    /// Look up a run by its stable product identity.
    pub fn run_by_stable_id(&self, run_id: RunId) -> Option<&SimulationRun> {
        self.runs.iter().find(|run| run.run_id == run_id)
    }

    /// Mutably look up a run by its stable product identity.
    pub fn run_by_stable_id_mut(&mut self, run_id: RunId) -> Option<&mut SimulationRun> {
        self.runs.iter_mut().find(|run| run.run_id == run_id)
    }

    /// Look up the run that owns an immutable result dataset.
    pub fn run_by_dataset_id(&self, dataset_id: DatasetId) -> Option<&SimulationRun> {
        self.runs.iter().find(|run| run.dataset_id == dataset_id)
    }

    /// Check if there are any runs with results
    pub fn has_results(&self) -> bool {
        !self.runs.is_empty()
    }

    /// Whether at least one immutable run has materialized an analysis
    /// document. A newly allocated or still-empty execution record is not a
    /// result dataset and must not enable result-only workbench surfaces.
    pub fn has_retained_result_dataset(&self) -> bool {
        self.newest_retained_result_run_index().is_some()
    }

    /// Index of the newest run that owns at least one retained analysis.
    /// Run history is newest-first.
    pub fn newest_retained_result_run_index(&self) -> Option<usize> {
        self.runs.newest_retained_result_run_index()
    }

    /// Get count of runs in history
    #[cfg(any(test, feature = "test-support"))]
    pub fn run_count(&self) -> usize {
        self.runs.len()
    }

    /// How many retained datasets are pinned as golden baselines.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn pinned_run_count(&self) -> usize {
        self.runs
            .iter()
            .filter(|run| run.retention().is_pinned())
            .count()
    }

    #[must_use]
    pub fn retained_plan_dataset_count(&self, plan_id: crate::product::SimulationPlanId) -> usize {
        self.runs.retained_plan_dataset_count(plan_id)
    }

    #[must_use]
    pub fn pinned_plan_run_count(&self, plan_id: crate::product::SimulationPlanId) -> usize {
        self.runs.pinned_plan_run_count(plan_id)
    }

    /// The retention limit in force: the project's own setting, else the one
    /// Preferences sets.
    ///
    /// Clamped to at least one: a limit of zero would discard the dataset the
    /// run just produced, which is never what "retain fewer" means.
    pub fn effective_retained_dataset_limit(&self) -> usize {
        self.retained_dataset_limit
            .or(self.preferred_dataset_limit)
            .unwrap_or(MAX_RUN_HISTORY)
            .max(1)
    }

    pub fn has_retained_op_state(
        &self,
        project_revision: crate::product::ObjectRevision,
        allow_changed_revision: bool,
    ) -> bool {
        rspice_results::run_history::has_retained_op_state(
            self.runs.iter().map(|run| &run.data),
            project_revision,
            allow_changed_revision,
        )
    }
}

/// A view's waveforms with the cross-probe index over them, built together: a large set is
/// built away from the frame, and the frame only swaps it in.
#[derive(Debug, Clone, Default)]
pub struct ShownWaveforms {
    waveforms: Vec<RetainedTrace>,
    node_to_waveform: HashMap<String, usize>,
}

impl ShownWaveforms {
    /// `waveforms`, each found by its name; of two with one name, the later.
    pub fn new(waveforms: Vec<RetainedTrace>) -> Self {
        let node_to_waveform = waveforms
            .iter()
            .enumerate()
            .map(|(index, waveform)| (waveform.name.clone(), index))
            .collect();
        Self {
            waveforms,
            node_to_waveform,
        }
    }
}

impl SimulationViewState {
    /// Replace the displayed waveform set and rebuild cross-probe mappings.
    pub fn replace_waveforms(&mut self, waveforms: Vec<RetainedTrace>) {
        self.install_waveforms(ShownWaveforms::new(waveforms));
    }

    /// Show `shown` in place of the displayed set, which is returned for the caller to let go
    /// of where its size costs no frame.
    pub fn install_waveforms(&mut self, shown: ShownWaveforms) -> ShownWaveforms {
        let previous = ShownWaveforms {
            waveforms: std::mem::replace(&mut self.waveforms, shown.waveforms),
            node_to_waveform: std::mem::replace(&mut self.node_to_waveform, shown.node_to_waveform),
        };
        self.data_version = self.data_version.wrapping_add(1);
        previous
    }
}
