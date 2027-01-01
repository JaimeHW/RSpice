//! The tasks of a run solving together.
//!
//! The run's first unfinished task, in the order the run declares them, is
//! the one the controller follows: its runner is [`SimulationController::runner`],
//! its live plot and engine lines are the ones drawn, and its result is the
//! next one the run keeps. Beside it, every later task whose needs are met
//! starts on a runner of its own, as many at once as the machine's cores and
//! memory and the reader's preference allow. A task that started early keeps
//! its place in the queue; when its turn comes its runner becomes the one
//! followed, and its lines and its result enter the run then. So results,
//! the Console and the run's log keep the declared order whatever order the
//! tasks finish in, and a run solves the same at any width.

use super::*;
use crate::simulation::execution::AuthorizedTaskDispatch;
use rspice_simulation::execution_artifact::PreparedArtifactProducer;

/// A task of the running run that its run has not kept a result for yet.
#[allow(
    clippy::large_enum_variant,
    reason = "one is moved a few times per task, beside a solve; a box per task buys nothing"
)]
pub(super) enum PendingTask {
    /// Waiting for its turn, or for the tasks it needs.
    Queued(AuthorizedTaskDispatch),
    /// Started before its turn, on a runner of its own.
    Started(Box<StartedEarly>),
    /// Ended by Stop before it finished, with a finished task after it: a
    /// run keeps its results in the order of its tasks without a gap, so at
    /// its turn the run notes that it was stopped.
    Stopped(Box<TaskTurn>),
}

impl PendingTask {
    /// The prepared task, when it has not started.
    pub(super) const fn queued(&self) -> Option<&AuthorizedTaskDispatch> {
        match self {
            Self::Queued(task) => Some(task),
            Self::Started(_) | Self::Stopped(_) => None,
        }
    }
}

/// A task started before its turn: what its turn needs of it, and how its
/// start went.
pub(super) struct StartedEarly {
    pub(super) turn: TaskTurn,
    pub(super) start: Result<EarlyRun, Box<SimulationError>>,
}

/// A task solving, or solved, on a runner of its own before its turn.
pub(super) struct EarlyRun {
    pub(super) runner: SimulationRunner,
    pub(super) artifact_producer: PreparedArtifactProducer,
    pub(super) periodic_carrier_hz: Option<f64>,
    pub(super) clock: TaskClock,
}

/// When a task started and finished: by the frame clock, which a task's
/// time in its run's log is measured by, and by the wall clock, which the
/// run's tables show.
#[derive(Debug, Clone, Copy)]
pub(super) struct TaskClock {
    /// The prepared task, as its result's provenance names it.
    pub(super) instance: crate::product::AnalysisInstanceId,
    pub(super) started: crate::time_compat::Instant,
    pub(super) started_unix: f64,
    pub(super) finished: Option<(crate::time_compat::Instant, f64)>,
}

impl TaskClock {
    pub(super) fn now(instance: crate::product::AnalysisInstanceId) -> Self {
        Self {
            instance,
            started: crate::time_compat::Instant::now(),
            started_unix: unix_seconds(),
            finished: None,
        }
    }

    /// Note that the task finished, the first time it is seen finished.
    pub(super) fn finish(&mut self) {
        if self.finished.is_none() {
            self.finished = Some((crate::time_compat::Instant::now(), unix_seconds()));
        }
    }

    /// How long the task solved for: to when it finished, or to now.
    pub(super) fn elapsed(&self) -> std::time::Duration {
        match self.finished {
            Some((finished, _)) => finished.duration_since(self.started),
            None => self.started.elapsed(),
        }
    }

    /// The task's row in the run's tables, once it has ended.
    fn row(&self) -> crate::state::StartedTask {
        crate::state::StartedTask {
            instance: self.instance,
            started: self.started_unix,
            finished: self.finished.map(|(_, unix)| unix),
            progress: None,
        }
    }

    /// The task's row while `runner` may still solve it: how far it has
    /// gone is what its own runner reports, until it has finished.
    fn row_on(&self, runner: &SimulationRunner) -> crate::state::StartedTask {
        let mut row = self.row();
        if self.finished.is_none() {
            row.progress = runner
                .progress_fraction()
                .map(|fraction| f64::from(fraction).clamp(0.0, 1.0));
        }
        row
    }
}

fn unix_seconds() -> f64 {
    crate::time_compat::checked_unix_time_ms().unwrap_or_default() as f64 / 1000.0
}

/// What a task's turn reads of the prepared task, kept apart from it: a task
/// started early hands the prepared task itself to its runner.
pub(super) struct TaskTurn {
    pub(super) label: String,
    pub(super) spec: AnalysisSpec,
    pub(super) config: Option<AnalysisConfig>,
    pub(super) instance_id: crate::product::AnalysisInstanceId,
    pub(super) authored_instance_id: crate::product::AnalysisInstanceId,
    pub(super) source_revision: crate::product::ObjectRevision,
    pub(super) snapshot_digest: crate::product::ContentDigest,
    pub(super) dependencies: Vec<crate::product::AnalysisInstanceId>,
    pub(super) pvt_point: Option<rspice_results::provenance::AnalysisResultPvtPoint>,
    pub(super) family_member: Option<rspice_results::provenance::AnalysisResultFamilyMember>,
    pub(super) transient_state: Option<rspice_results::provenance::AnalysisResultTransientState>,
    pub(super) touchstone_export: TouchstoneExportPolicy,
    pub(super) config_digest: crate::product::ContentDigest,
    pub(super) spec_options: SpecExecutionOptions,
    pub(super) execution_limits: rspice_core::ResourceLimits,
    /// What an operating point's result says it was solved from: its deck
    /// written out, and the point it was solved at.
    pub(super) op_source_digest: Option<crate::product::ContentDigest>,
    pub(super) saved_output_contracts: Vec<PreparedSavedOutput>,
}

impl TaskTurn {
    pub(super) fn of(task: &AuthorizedTaskDispatch) -> Self {
        Self {
            label: task.label().to_owned(),
            spec: task.spec().clone(),
            config: task.config().cloned(),
            instance_id: task.instance_id(),
            authored_instance_id: task.authored_instance_id(),
            source_revision: task.source_revision(),
            snapshot_digest: task.snapshot_digest(),
            dependencies: task.dependencies().to_vec(),
            pvt_point: task.pvt_point().cloned(),
            family_member: task.family_member().cloned(),
            transient_state: task.transient_state(),
            touchstone_export: task.touchstone_export_policy().clone(),
            config_digest: task.config_digest(),
            spec_options: task.spec_options().clone(),
            execution_limits: task.execution_limits(),
            op_source_digest: match task.config() {
                Some(AnalysisConfig::DcOp(config)) => Some(
                    rspice_simulation::execution_identity::operating_point_effective_source_digest_of(
                        task.executable_netlist_digest(),
                        config.run_point.clone(),
                    ),
                ),
                _ => None,
            },
            saved_output_contracts: task.saved_output_contracts().to_vec(),
        }
    }
}

/// The runners a run's tasks solve on beside the one followed, and how many
/// of its tasks may solve at once.
#[derive(Default)]
pub(super) struct TaskPool {
    /// How many of the running run's tasks may solve at once.
    pub(super) width: usize,
    /// How many of its tasks the memory free as the run started holds,
    /// solving or finished and waiting for their turn.
    pub(super) held: usize,
    /// Runners free to take a task.
    pub(super) idle: Vec<SimulationRunner>,
    /// Runners whose task was stopped, until their threads end.
    pub(super) stopping: Vec<SimulationRunner>,
}

impl TaskPool {
    /// A runner for a task of the run `head` solves, solving inside the
    /// threads every task of the run shares.
    pub(super) fn runner_for_run_of(&mut self, head: &SimulationRunner) -> SimulationRunner {
        let mut runner = self.idle.pop().unwrap_or_default();
        runner.share_run_with(head);
        runner.run_in_shared_pool(true);
        runner
    }

    /// Stop `runner`'s task, and keep the runner until its thread ends.
    pub(super) fn stop(&mut self, mut runner: SimulationRunner) {
        runner.keep_partial_transients(false);
        runner.abort();
        self.stopping.push(runner);
    }

    /// Take back every stopped runner whose thread has ended.
    pub(super) fn collect_stopped(&mut self) {
        let mut index = 0;
        while index < self.stopping.len() {
            if self.stopping[index].is_running() {
                index += 1;
                continue;
            }
            let mut runner = self.stopping.swap_remove(index);
            // What a stopped task returned is not kept: its run has moved on.
            drop(runner.poll_result());
            self.idle.push(runner);
        }
    }

    /// Let go of every runner a replaced design's run held: their threads
    /// are told to stop and left to end on their own.
    pub(super) fn reset_for_design_replacement(&mut self) {
        for runner in self.stopping.iter_mut().chain(self.idle.iter_mut()) {
            runner.reset_for_design_replacement();
        }
        self.idle.append(&mut self.stopping);
    }
}

/// How many tasks of `task_bytes` each the memory free now holds. A browser
/// runs one task at a time.
pub(super) fn tasks_memory_holds(task_bytes: u64) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = task_bytes;
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::machine_memory().map_or(usize::MAX, |memory| {
            usize::try_from(memory.free_bytes / task_bytes.max(1)).unwrap_or(usize::MAX)
        })
    }
}

/// How many tasks of a run may solve at once on this machine: one a core,
/// no more than the reader's preference, and no more than the `held` the
/// memory free as the run starts holds. At least one: a run the memory free
/// cannot hold two tasks of runs them one at a time and still finishes. A
/// browser runs one task at a time.
pub(super) fn pool_width(preference: Option<usize>, held: usize) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (preference, held);
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let cores = usize::try_from(
            rspice_simulation::execution::ExecutionTargetCapabilities::current()
                .max_parallel_tasks(),
        )
        .unwrap_or(usize::MAX);
        cores.min(preference.unwrap_or(usize::MAX)).min(held).max(1)
    }
}

impl SimulationController {
    /// Start every task whose needs are met on a runner of its own, in the
    /// order the run declares them, while the run has room for another.
    ///
    /// A task waits for its turn when it needs another task's result (an
    /// analysis reading its parent's operating point or waveforms, a card
    /// linearized at a transient's state) until that result is kept; when it
    /// runs a Verilog-A or Verilog design, whose file writes are ordered
    /// across the run; and when it is a sweep's family, assembled from its
    /// points' results at its turn. A task that finished before its turn
    /// holds its result until then, so it counts against the memory the run
    /// started with as one solving does.
    pub(super) fn fill_pool(&mut self, state: &impl RunHost) {
        if self.pool.width <= 1
            || self.current_run_id.is_none()
            || state.model().simulation.cancellation_is_pending()
        {
            return;
        }
        // A task this frame finds ended is noted ended before another takes
        // its core, so no two clocks say more solved at once than did.
        self.note_finished_tasks();
        let mut solving = usize::from(self.runner.is_running());
        let mut held = 1;
        for task in &self.pending_analyses {
            if let PendingTask::Started(early) = task
                && let Ok(run) = &early.start
            {
                held += 1;
                solving += usize::from(run.runner.is_running());
            }
        }
        let mut index = 0;
        while solving < self.pool.width
            && held < self.pool.held
            && index < self.pending_analyses.len()
        {
            let ready = self.pending_analyses[index]
                .queued()
                .is_some_and(|task| self.may_start_early(task));
            if !ready {
                index += 1;
                continue;
            }
            let Some(PendingTask::Queued(task)) = self.pending_analyses.remove(index) else {
                unreachable!("the task was checked to be waiting");
            };
            let started = self.start_early(task);
            self.pending_analyses
                .insert(index, PendingTask::Started(Box::new(started)));
            solving += 1;
            held += 1;
            index += 1;
        }
    }

    fn may_start_early(&self, task: &AuthorizedTaskDispatch) -> bool {
        let kept = |instance: &crate::product::AnalysisInstanceId| {
            self.successful_analysis_instances.contains(instance)
        };
        !self.point_families.declares(task.instance_id())
            && !task.runs_hdl()
            && task.dependencies().iter().all(kept)
            && task
                .transient_state()
                .is_none_or(|state| kept(&state.parent))
    }

    /// Start `task` before its turn on a runner of its own.
    fn start_early(&mut self, task: AuthorizedTaskDispatch) -> StartedEarly {
        let turn = TaskTurn::of(&task);
        let streams = self.streams_live_for(&turn.saved_output_contracts);
        let mut runner = self.pool.runner_for_run_of(&self.runner);
        let clock = TaskClock::now(turn.instance_id);
        let start = match Self::start_on(
            &mut runner,
            task,
            &self.execution_artifacts,
            self.pending_analyses.iter().filter_map(PendingTask::queued),
            streams,
        ) {
            Ok((artifact_producer, periodic_carrier_hz)) => Ok(EarlyRun {
                runner,
                artifact_producer,
                periodic_carrier_hz,
                clock,
            }),
            Err(error) => {
                self.pool.idle.push(runner);
                Err(error)
            }
        };
        log::info!(
            "Started {} before its turn ({} of the run's tasks solving at once at most)",
            turn.label,
            self.pool.width
        );
        StartedEarly { turn, start }
    }

    /// Resolve `task`'s needs from `artifacts` and start it on `runner`: the
    /// producer its result is passed on through, and the fundamental of the
    /// periodic carrier it is solved against, when it has one. `waiting` are
    /// the run's tasks still to start: a state they resume from is kept as
    /// this one saves it.
    pub(super) fn start_on<'a>(
        runner: &mut SimulationRunner,
        task: AuthorizedTaskDispatch,
        artifacts: &HashMap<crate::product::AnalysisInstanceId, ExecutionArtifactEnvelope>,
        waiting: impl IntoIterator<Item = &'a AuthorizedTaskDispatch>,
        stream_transient_samples: bool,
    ) -> Result<(PreparedArtifactProducer, Option<f64>), Box<SimulationError>> {
        let dispatch = task
            .resolve_dependency_artifacts(artifacts)
            .map_err(|error| Box::new(SimulationError::InvalidConfig(error.to_string())))?;
        let producer = dispatch
            .artifact_producer()
            .map_err(|error| Box::new(SimulationError::InvalidConfig(error.to_string())))?;
        // The carrier this task is about to be solved against, taken from the
        // resolved artifact rather than from the request: the shooting
        // solver moves an autonomous period off the authored guess, so only
        // the retained result says what the basis is.
        let carrier = dispatch
            .dependencies()
            .periodic_state()
            .ok()
            .map(|state| state.operating_point().analysis().result.frequency);
        runner.keep_transient_checkpoints(producer.resumed_checkpoints(waiting));
        runner
            .start_prepared(dispatch, stream_transient_samples)
            .map_err(Box::new)?;
        Ok((producer, carrier))
    }

    /// Note when each task started early finished, as a frame first sees it.
    pub(super) fn note_finished_tasks(&mut self) {
        for task in &mut self.pending_analyses {
            if let PendingTask::Started(early) = task
                && let Ok(run) = &mut early.start
                && !run.runner.is_running()
            {
                run.clock.finish();
            }
        }
        if let Some(clock) = self.current_task_clock.as_mut()
            && !self.runner.is_running()
        {
            clock.finish();
        }
    }

    /// Drop every task of the run not yet started, and stop every task
    /// started before its turn: nothing more of the run starts.
    pub(super) fn clear_pending_tasks(&mut self) {
        for task in self.pending_analyses.drain(..) {
            if let PendingTask::Started(early) = task
                && let Ok(mut run) = early.start
            {
                run.clock.finish();
                self.ended_tasks.push(run.clock.row());
                self.pool.stop(run.runner);
            }
        }
    }

    /// End the run on Stop: every task that has finished is kept, for the
    /// run to take at its turn, and every other is stopped or never starts.
    /// A sweep's family is kept where every point of it finished. A task
    /// stopped before a kept one keeps its place, for the run to note.
    pub(super) fn stop_unfinished_tasks(&mut self) {
        let mut unfinished = std::collections::HashSet::new();
        // A runner told to stop says its task was stopped even where the
        // task had finished, so one that finished is not told.
        if self.runner.is_running() {
            self.runner.abort();
            self.stopped_short = true;
            unfinished.extend(self.running_task);
        }
        let mut kept = 0;
        let mut tasks = VecDeque::with_capacity(self.pending_analyses.len());
        for task in std::mem::take(&mut self.pending_analyses) {
            let turn = match task {
                PendingTask::Queued(task)
                    if self.point_families.declares(task.instance_id())
                        && !unfinished.contains(&task.authored_instance_id()) =>
                {
                    tasks.push_back(PendingTask::Queued(task));
                    kept = tasks.len();
                    continue;
                }
                PendingTask::Queued(task) => TaskTurn::of(&task),
                PendingTask::Started(early) => match *early {
                    StartedEarly {
                        turn,
                        start: Ok(mut run),
                    } if run.runner.is_running() => {
                        run.clock.finish();
                        self.ended_tasks.push(run.clock.row());
                        self.pool.stop(run.runner);
                        turn
                    }
                    ended => {
                        tasks.push_back(PendingTask::Started(Box::new(ended)));
                        kept = tasks.len();
                        continue;
                    }
                },
                PendingTask::Stopped(turn) => *turn,
            };
            self.stopped_short = true;
            unfinished.insert(turn.authored_instance_id);
            tasks.push_back(PendingTask::Stopped(Box::new(turn)));
        }
        tasks.truncate(kept);
        self.pending_analyses = tasks;
    }

    /// Note the task followed until now among the run's ended tasks, as its
    /// turn passes or the run ends.
    pub(super) fn retire_followed_task(&mut self) {
        if let Some(mut clock) = self.current_task_clock.take() {
            clock.finish();
            self.ended_tasks.push(clock.row());
        }
    }

    /// Whether any task of the run solves on a runner of its own, or a
    /// stopped one has not ended yet.
    pub(super) fn pool_is_solving(&self) -> bool {
        !self.pool.stopping.is_empty()
            || self.pending_analyses.iter().any(|task| match task {
                PendingTask::Started(early) => early
                    .start
                    .as_ref()
                    .is_ok_and(|run| run.runner.is_running()),
                PendingTask::Queued(_) | PendingTask::Stopped(_) => false,
            })
    }

    /// Keep in the run the record of `started` tasks is of when each of
    /// them that ended started and ended, so the times outlast the record.
    pub(super) fn keep_task_times(&self, model: &mut Model, started: &[crate::state::StartedTask]) {
        let Some(sequence) = self.clock_run else {
            return;
        };
        let Some(run) = model.simulation.retained.run_by_sequence(sequence) else {
            return;
        };
        let fresh = started
            .iter()
            .filter_map(|task| {
                Some(rspice_results::run::TaskTime {
                    task: task.instance,
                    started: task.started,
                    ended: task.finished?,
                })
            })
            .filter(|time| run.task_time(time.task) != Some(time))
            .collect::<Vec<_>>();
        if fresh.is_empty() {
            return;
        }
        if let Some(run) = model.simulation.retained.run_by_sequence_mut(sequence) {
            for time in fresh {
                run.note_task_time(time);
            }
        }
    }

    /// Every task of the latest run that has started, in declared order, as
    /// the run's tables show them: those whose turn has passed, the one
    /// followed, and those started before their turn. Each one solving
    /// states how far it has gone by its own runner.
    pub(super) fn started_tasks(&self) -> Vec<crate::state::StartedTask> {
        let early = self.pending_analyses.iter().filter_map(|task| match task {
            PendingTask::Started(early) => early
                .start
                .as_ref()
                .ok()
                .map(|run| run.clock.row_on(&run.runner)),
            PendingTask::Queued(_) | PendingTask::Stopped(_) => None,
        });
        self.ended_tasks
            .iter()
            .cloned()
            .chain(
                self.current_task_clock
                    .as_ref()
                    .map(|clock| clock.row_on(&self.runner)),
            )
            .chain(early)
            .collect()
    }
}
