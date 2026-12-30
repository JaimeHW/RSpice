//! Simulation Runner - Async Simulation Execution
//!
//! Provides the bridge between a frontend and the rspice-core simulation
//! engine with:
//! - Execution of one prepared task at a time, on a background thread
//!   natively or in the module worker in the browser
//! - Thread-safe progress updates
//! - Abort capability
//! - Lossless, ordered delivery of accepted transient samples, and the run's
//!   engine log
//! - The latest Monte Carlo journal and transient checkpoint, kept even when
//!   a run is cancelled

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;

use crate::error::SimulationError;
use crate::execution_options::SpecExecutionOptions;
pub(crate) use rspice_simulation_contract::worker_protocol::AnalysisExecutionEnvironment;

use crate::engine_log::{EngineLogLine, EngineLogQueue, EngineLogSeal, RunLogSink};

use super::execution::ResolvedTaskDispatch;
use super::status::{SimulationProgress, SimulationStatus};
use crate::execution_artifact::ResolvedExecutionDependencies;
use crate::results::SimulationResult;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::config::AnalysisConfig;

#[cfg(test)]
mod transient_checkpoint_tests;
use crate::live_transient::{
    LiveTransientPublisher, LiveTransientQueue, TransientSampleDelta, TransientSampleObserver,
};

#[cfg(test)]
mod device_e2e_tests;
/// Reachable from anywhere in the crate under test because the surfaces that
/// judge a specification live outside `crate::simulation` and must be able to
/// ask the executor for real per-point evidence rather than invent it.
#[cfg(test)]
pub(crate) mod pvt_point_evidence;
mod spec;
pub(crate) use spec::{analysis_config_from_spec, hb_run_config, spliced_run_temperature};
#[cfg(any(target_arch = "wasm32", test))]
mod wasm_worker;
// Test tooling that drives the worker from outside a browser compiles the
// contract natively for its byte transport alone, so most of it goes unused
// there.
#[cfg(any(target_arch = "wasm32", feature = "test-support", test))]
#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    allow(dead_code, unused_imports)
)]
pub(crate) mod worker_contract;
/// The browser worker's transport as bytes, for test tooling that drives the
/// worker image from outside a browser.
#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub mod worker_wire {
    pub use super::worker_contract::wire::{
        WorkerWireRequest, worker_wire_request, worker_wire_result,
    };
}

pub(crate) mod study;

//=============================================================================
// Simulation Runner
//=============================================================================

/// What a transient had solved when it was stopped or failed.
#[derive(Debug, Clone)]
pub struct PartialRows {
    /// The rows, from the first its result shows, as the result of a transient that came no
    /// further.
    pub result: SimulationResult,
    /// What it solved past them that its host had no room for.
    pub left_out: Option<RowsLeftOut>,
}

/// The rows a transient solved that its host had no room to keep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowsLeftOut {
    /// The time of the last row kept, in seconds.
    pub kept_to_s: f64,
    /// How many rows came after it.
    pub rows: u64,
    /// The time of the last of those, in seconds.
    pub solved_to_s: f64,
}

#[derive(Debug, Clone)]
pub(crate) enum SimulationRequest {
    Config(Box<AnalysisConfig>),
    Spec {
        spec: Box<AnalysisSpec>,
        options: Box<SpecExecutionOptions>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct NetlistInput {
    netlist: Arc<str>,
    source_path: Option<PathBuf>,
    /// The directory the run's relative HDL file paths resolve against: its
    /// source's own, as `rspice run` resolves them beside its deck.
    hdl_deck_directory: Option<PathBuf>,
    project_veriloga_runtimes: crate::veriloga::PreparedVerilogARuntimeSet,
    measurement_references: crate::measurement_references::PreparedMeasurementReferences,
    data_files: crate::data_files::PreparedDataFiles,
    dependencies: ResolvedExecutionDependencies,
    environment: Option<AnalysisExecutionEnvironment>,
    stream_transient_samples: bool,
    execution_limits: rspice_core::ResourceLimits,
}

/// Thread-safe simulation runner
///
/// Manages simulation execution on a background thread with progress tracking
/// and abort capability.
pub struct SimulationRunner {
    /// Current progress (thread-safe)
    progress: Arc<Mutex<SimulationProgress>>,

    /// Abort flag
    abort_flag: Arc<AtomicBool>,

    /// Accepted transient points waiting for the UI controller. This is
    /// deliberately separate from progress: progress may be coalesced, while
    /// waveform samples must remain lossless and ordered.
    transient_samples: Arc<Mutex<LiveTransientQueue>>,

    /// What the engine logged during this run, waiting for the UI controller.
    ///
    /// Beside `transient_samples` and for the same reasons: the solver thread
    /// writes it, the controller drains it once a frame, and it is cleared with
    /// the rest of the per-run state when a request starts. It is not folded
    /// into progress because a log line is a statement the run made, not a
    /// value that may be coalesced.
    engine_log: Arc<Mutex<EngineLogQueue>>,

    transient_checkpoint: crate::transient_checkpoint::CheckpointQueue,
    /// Every checkpoint image the current task published, in order.
    transient_checkpoint_log: crate::transient_checkpoint::CheckpointLog,
    /// Which code the current task ran, recorded by every circuit it built.
    backends: rspice_core::backends::BackendRecorder,
    /// What the current task drew, recorded where each draw is made.
    draws: rspice_core::statistical_draws::DrawRecorder,

    /// States a transient task captured for the state cards bound to it,
    /// which their tasks take when this runner starts them. Kept across
    /// requests: that is the whole of its purpose.
    #[cfg(not(target_arch = "wasm32"))]
    transient_states: Arc<crate::engine_services::TransientStateStore>,

    /// The storage budget of the run whose tasks this runner solves: one count of the bytes they
    /// write to the results store, kept across its tasks until the next run's replaces it.
    #[cfg(not(target_arch = "wasm32"))]
    storage_budget: Option<Arc<crate::results_store::StorageBudget>>,

    /// The drive the run whose tasks this runner solves writes its results to, and the guard that
    /// pauses its writes at the drive's reserve; kept across its tasks until the next run's
    /// replaces it.
    #[cfg(not(target_arch = "wasm32"))]
    run_drive: Option<crate::results_store::RunDrive>,

    /// The segment the running transient writes, while it writes it, so the controller draws the
    /// rows written so far from it.
    #[cfg(not(target_arch = "wasm32"))]
    live_segment: crate::results_store::LiveSegmentSlot,

    /// Where the running transient leaves the rows it had if it is stopped or fails; none for a
    /// run that keeps no such rows.
    #[cfg(not(target_arch = "wasm32"))]
    partial_transient: Option<crate::partial_transient::PartialTransientSlot>,

    /// The rows the running transient has sent from its worker, for when it is stopped or fails;
    /// none for a run that keeps no such rows.
    #[cfg(target_arch = "wasm32")]
    streamed_rows: Option<crate::streamed_rows::StreamedRowsSlot>,

    /// The files the run's analyses opened for writing, which every engine
    /// its tasks build shares, so a later analysis appends where an earlier
    /// one wrote (LRM 2.4 section 9.5.1.1). A browser task runs on a copy in
    /// the worker, and the record it returns replaces this one's.
    hdl_run_files: rspice_core::config::HdlRunFiles,

    /// Whether the tasks this runner starts solve inside the pool of threads
    /// every task of a run shares ([`Self::run_in_shared_pool`]).
    #[cfg(not(target_arch = "wasm32"))]
    shared_pool: bool,

    /// The pool a test sized for this runner's tasks, in place of the one
    /// every runner of the process shares ([`Self::solve_in`]).
    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
    test_pool: Option<TestTaskPool>,

    /// Current simulation thread handle
    thread_handle: Option<JoinHandle<Result<SimulationResult, SimulationError>>>,

    /// Completed inline result waiting for the controller to poll it.
    pending_result: Option<Result<SimulationResult, SimulationError>>,

    /// Reads the running task's reported locations back to the files that
    /// wrote them, when its deck expanded included files.
    source_locator: crate::execution::TaskSourceLocator,

    /// Browser worker state. Native builds use `thread_handle`.
    #[cfg(target_arch = "wasm32")]
    worker_handle: wasm_worker::WorkerHandle,
}

impl Default for SimulationRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulationRunner {
    /// Create a new simulation runner
    pub fn new() -> Self {
        Self {
            progress: Arc::new(Mutex::new(SimulationProgress::default())),
            abort_flag: Arc::new(AtomicBool::new(false)),
            transient_samples: Arc::new(Mutex::new(LiveTransientQueue::default())),
            engine_log: Arc::new(Mutex::new(EngineLogQueue::default())),
            transient_checkpoint: Arc::new(Mutex::new(None)),
            transient_checkpoint_log: Arc::new(Mutex::new(Vec::new())),
            backends: Default::default(),
            draws: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            transient_states: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            storage_budget: None,
            #[cfg(not(target_arch = "wasm32"))]
            run_drive: None,
            #[cfg(not(target_arch = "wasm32"))]
            live_segment: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            partial_transient: None,
            #[cfg(target_arch = "wasm32")]
            streamed_rows: None,
            hdl_run_files: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            shared_pool: false,
            #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
            test_pool: None,
            thread_handle: None,
            pending_result: None,
            source_locator: Default::default(),
            #[cfg(target_arch = "wasm32")]
            worker_handle: wasm_worker::WorkerHandle::new(),
        }
    }

    /// Check if a simulation is currently running
    pub fn is_running(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        if self.worker_handle.is_running() {
            return true;
        }

        if let Some(ref handle) = self.thread_handle {
            !handle.is_finished()
        } else {
            false
        }
    }

    pub fn engine_availability(&self) -> super::status::EngineAvailability {
        #[cfg(target_arch = "wasm32")]
        {
            self.worker_handle.availability()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            super::status::EngineAvailability::Ready
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn set_engine_wakeup(&mut self, wakeup: Arc<dyn Fn() + Send + Sync>) {
        self.worker_handle.set_wakeup(wakeup);
    }

    /// Observe backend qualification without granting access to worker state.
    #[cfg(target_arch = "wasm32")]
    pub fn set_engine_capability_observer(
        &mut self,
        observer: Arc<dyn Fn(Option<crate::status::EngineJitObservation>) + Send + Sync>,
    ) {
        self.worker_handle.set_capability_observer(observer);
    }

    /// Retry backend startup without queuing a simulation or disturbing a
    /// completion that the controller still owns.
    pub fn retry_engine_startup(&mut self) -> Result<(), SimulationError> {
        if !self.can_accept_prepared_task() {
            return Err(SimulationError::AlreadyRunning);
        }
        #[cfg(target_arch = "wasm32")]
        self.worker_handle.retry_startup()?;
        Ok(())
    }

    /// Get current status
    pub fn status(&self) -> SimulationStatus {
        lock_progress(&self.progress, "SimulationRunner::status")
            .status
            .clone()
    }

    /// Get current progress percentage (0.0 to 1.0)
    pub fn progress_fraction(&self) -> Option<f32> {
        lock_progress(&self.progress, "SimulationRunner::progress_fraction")
            .status
            .progress()
    }

    /// Hold the tasks started from here on, a run's, to its plan's storage budget of `limit`
    /// bytes, one count across all of them that starts at nothing; `None` holds them to none.
    /// Its transients stop, keeping what they wrote, at the write that would pass it. A browser
    /// run keeps its results in memory, which the run's own retention check holds to the budget.
    pub fn begin_storage_budget(&mut self, limit: Option<u64>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.storage_budget = limit.map(crate::results_store::StorageBudget::new);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = limit;
    }

    /// Whether a transient started from here on that is stopped or fails leaves the rows it had
    /// for [`Self::take_partial_transient`]. Turned off, one still solving leaves none either. A
    /// browser run leaves those its worker sent for the live plot, and none where it sends none.
    pub fn keep_partial_transients(&mut self, keep: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        if keep != self.partial_transient.is_some() {
            self.partial_transient = keep.then(Arc::default);
        }
        #[cfg(target_arch = "wasm32")]
        if keep != self.streamed_rows.is_some() {
            self.streamed_rows = keep.then(|| crate::streamed_rows::slot(0.0));
        }
    }

    /// What the last transient had solved when it was stopped or failed, once: every row it
    /// accepted, with nothing measured over them. `None` for a task that came to its result, one
    /// that is no transient, and one that ended before its first row.
    pub fn take_partial_transient(&self) -> Option<PartialRows> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.partial_transient
                .as_ref()?
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
                .map(|result| PartialRows {
                    result,
                    left_out: None,
                })
        }
        #[cfg(target_arch = "wasm32")]
        self.streamed_rows
            .as_ref()?
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Pause the tasks started from here on, a run's, at `guard`'s reserve on the drive their
    /// results go to, one guard across all of them; `None` writes them on until the drive fills.
    /// A browser run keeps its results in memory, and writes to no drive.
    pub fn begin_disk_guard(&mut self, guard: Option<Arc<rspice_results_store::DiskGuard>>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.run_drive = guard.map(crate::results_store::RunDrive::guarded);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = guard;
    }

    /// Start a new run's record of the files its analyses write: the tasks
    /// started from here on share it, and none appends to what an earlier
    /// run wrote.
    pub fn begin_hdl_run(&mut self) {
        self.hdl_run_files = Default::default();
    }

    /// Solve the tasks started from here on as one of the tasks of `run`'s
    /// run: one count of what they write against its storage budget, one
    /// guard on its results drive, one record of the files its designs
    /// write, and one store of the states a transient captured for the cards
    /// bound to it, whichever runner solves each task.
    pub fn share_run_with(&mut self, run: &SimulationRunner) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.transient_states = Arc::clone(&run.transient_states);
            self.storage_budget.clone_from(&run.storage_budget);
            self.run_drive.clone_from(&run.run_drive);
            self.keep_partial_transients(run.partial_transient.is_some());
        }
        #[cfg(target_arch = "wasm32")]
        self.keep_partial_transients(run.streamed_rows.is_some());
        #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
        self.test_pool.clone_from(&run.test_pool);
        self.hdl_run_files = run.hdl_run_files.clone();
    }

    /// Solve the tasks started from here on inside the one pool of threads
    /// every task of a run shares, sized to the machine's cores, rather than
    /// on a thread of its own: a task's own parallel work (a sweep's points,
    /// a Monte Carlo's trials) then runs on the same threads as the tasks
    /// beside it, so several tasks at once never ask for more threads than
    /// the machine has. A browser runs one task at a time, in its worker.
    pub fn run_in_shared_pool(&mut self, shared: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shared_pool = shared;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = shared;
    }

    /// Solve the tasks of this runner's run, and of every runner that shares
    /// its run, in `pool`, however many of them solve at once, rather than in
    /// the pool every runner of the process shares or on threads of their
    /// own: how a test gives a run fewer threads than the machine has, or
    /// holds its tasks mid-run ([`TestTaskPool::hold`]).
    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
    pub fn solve_in(&mut self, pool: &TestTaskPool) {
        self.test_pool = Some(pool.clone());
    }

    /// Abort current simulation
    pub fn abort(&self) {
        self.abort_flag.store(true, Ordering::SeqCst);
        #[cfg(target_arch = "wasm32")]
        self.worker_handle.abort();
    }

    /// Drain every accepted transient point published since the previous UI
    /// update. The engine has already retained the authoritative full result;
    /// this queue exists only for responsive live presentation.
    pub fn drain_transient_samples(&self) -> Vec<TransientSampleDelta> {
        let mut samples = match self.transient_samples.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                log::warn!("Recovered poisoned live-transient queue in runner");
                poisoned.into_inner()
            }
        };
        samples.drain()
    }

    /// The segment the running transient writes its rows to, while it writes them: the rows
    /// written so far are read from there, and no accepted point is copied to this side.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn live_segment(&self) -> Option<PathBuf> {
        self.live_segment
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Drain everything the engine logged since the previous UI update.
    ///
    /// The controller writes these into the Console as `ENG` rows. The run's
    /// own bound is inside the queue, so a solver that never stops talking
    /// cannot grow this without limit.
    pub fn drain_engine_log(&self) -> Vec<EngineLogLine> {
        let mut lines = crate::engine_log::lock_queue(&self.engine_log).drain();
        // A parse warning the task logs names its card's line as the run's
        // advisory of it does, so the Console can leave out the repeat.
        for line in &mut lines {
            if line.origin == crate::engine_log::EngineLogOrigin::Engine {
                line.message = self
                    .source_locator
                    .locate_warning(std::mem::take(&mut line.message));
            }
        }
        lines
    }

    /// Take what the finished task raised and went on to complete with.
    ///
    /// Delivered when the task's solving thread ends, before its result can
    /// be polled, so the controller takes them with the result they belong
    /// to.
    pub fn drain_engine_notices(&self) -> Vec<rspice_core::notice::RecordedNotice> {
        crate::engine_log::lock_queue(&self.engine_log).drain_notices()
    }

    /// What the current task's engine log withheld and suppressed, for the
    /// run's own log to account for before the next task clears the queue.
    pub fn engine_log_tally(&self) -> EngineLogSeal {
        let queue = crate::engine_log::lock_queue(&self.engine_log);
        EngineLogSeal {
            withheld: queue.withheld(),
            suppressed_warnings: queue.suppressed_warnings(),
        }
    }

    /// Every checkpoint image the last task published, in publication order:
    /// for a transient with a checkpoint schedule, one per scheduled time it
    /// reached. A resume bound to that transient is captured from these
    /// ([`crate::execution_artifact::PreparedArtifactProducer::capture_with_transient_checkpoints`]).
    pub fn take_task_transient_checkpoints(&self) -> Vec<Arc<[u8]>> {
        std::mem::take(
            &mut *self
                .transient_checkpoint_log
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
        )
    }

    /// Which code the last task ran: the analog backends and digital engines
    /// of every circuit it built, here or in the browser worker. Read it with
    /// the task's result; the next task starts a new record. `None` until the
    /// task builds a circuit.
    pub fn execution_backends(&self) -> Option<rspice_core::backends::ExecutionBackends> {
        self.backends.snapshot()
    }

    /// What the last task drew, quantity by quantity, from the statistics
    /// its circuit states, leaving none for the next: what a Monte Carlo
    /// trial varied. Read it with the task's result; a task run in the
    /// browser worker records none.
    pub fn take_trial_draws(&self) -> rspice_core::statistical_draws::TrialDraws {
        self.draws.take()
    }

    /// Most recent complete transient state, retained even when a run is cancelled.
    pub fn take_transient_checkpoint(&self) -> Option<Arc<[u8]>> {
        self.transient_checkpoint
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Abort and discard all runner-local completion/progress state.
    ///
    /// Native worker threads cannot be force-killed, but setting the shared
    /// abort flag and dropping the join handle detaches stale work so its
    /// eventual result cannot be polled into a replacement document.
    pub fn reset_for_design_replacement(&mut self) {
        self.abort();
        self.thread_handle = None;
        self.pending_result = None;
        self.abort_flag = Arc::new(AtomicBool::new(false));
        self.progress = Arc::new(Mutex::new(SimulationProgress::default()));
        self.transient_samples = Arc::new(Mutex::new(LiveTransientQueue::default()));
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.live_segment = Arc::default();
            // The task let go of finds nobody waiting for its rows.
            self.partial_transient = None;
        }
        self.engine_log = Arc::new(Mutex::new(EngineLogQueue::default()));
        self.transient_checkpoint = Arc::new(Mutex::new(None));
        self.backends = rspice_core::backends::BackendRecorder::new();
        self.draws = rspice_core::statistical_draws::DrawRecorder::new();

        #[cfg(target_arch = "wasm32")]
        {
            self.streamed_rows = None;
            let _ = self.worker_handle.poll_result();
        }
    }

    /// Check if aborted
    #[cfg(test)]
    pub fn is_aborted(&self) -> bool {
        self.abort_flag.load(Ordering::SeqCst)
    }

    /// Poll for completion and get result
    ///
    /// Returns `Some(result)` if simulation completed, `None` if still running or no simulation.
    pub fn poll_result(&mut self) -> Option<Result<SimulationResult, SimulationError>> {
        if let Some(result) = self.pending_result.take() {
            return Some(self.result_after_abort(result));
        }

        #[cfg(target_arch = "wasm32")]
        if let Some(result) = self.worker_handle.poll_result() {
            return Some(self.result_after_abort(result));
        }

        // Check if thread is finished
        let is_finished = self.thread_handle.as_ref().is_some_and(|h| h.is_finished());

        if is_finished {
            // Take the handle and join
            if let Some(handle) = self.thread_handle.take() {
                let result = match handle.join() {
                    Ok(result) => result,
                    Err(_) => Err(SimulationError::ThreadPanic),
                };
                return Some(self.result_after_abort(result));
            }
        }

        None
    }

    fn result_after_abort(
        &self,
        result: Result<SimulationResult, SimulationError>,
    ) -> Result<SimulationResult, SimulationError> {
        if self.abort_flag.load(Ordering::SeqCst) {
            Err(SimulationError::Aborted)
        } else {
            result.map_err(|error| self.source_locator.locate(error))
        }
    }

    fn has_unpolled_result(&self) -> bool {
        let has_native_result = self.pending_result.is_some()
            || self
                .thread_handle
                .as_ref()
                .is_some_and(|handle| handle.is_finished());

        #[cfg(target_arch = "wasm32")]
        {
            has_native_result || self.worker_handle.has_unpolled_result()
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            has_native_result
        }
    }

    /// Whether a new prepared task can be accepted without displacing either
    /// active work or a completion that the controller has not consumed yet.
    ///
    /// A finished native thread is intentionally still busy from the
    /// controller's perspective until `poll_result` joins it. This closes the
    /// otherwise small window where a second Run action could overwrite the
    /// batch metadata needed to classify that completion.
    pub fn can_accept_prepared_task(&self) -> bool {
        !self.is_running() && !self.has_unpolled_result()
    }

    #[cfg(test)]
    pub(crate) fn store_pending_result(
        &mut self,
        result: Result<SimulationResult, SimulationError>,
    ) -> Result<(), SimulationError> {
        if self.pending_result.is_some() || self.thread_handle.is_some() {
            return Err(SimulationError::AlreadyRunning);
        }

        self.pending_result = Some(result);
        Ok(())
    }

    /// Dispatch one task taken from an authorized immutable run snapshot.
    ///
    /// Prepared netlists are self-contained, so a source path is deliberately
    /// unavailable here: the worker cannot reopen editor-era dependencies.
    pub fn start_prepared(
        &mut self,
        dispatch: ResolvedTaskDispatch,
        stream_transient_samples: bool,
    ) -> Result<(), SimulationError> {
        let transient_states = dispatch.transient_state_role();
        let source_locator = dispatch.source_locator();
        let (request, input) = prepared_request(dispatch, stream_transient_samples);
        self.start_request(request, input, transient_states)?;
        self.source_locator = source_locator;
        Ok(())
    }

    /// Start a simulation with the given configuration
    ///
    /// Returns error if a simulation is already running.
    #[cfg(test)]
    fn start(&mut self, config: AnalysisConfig, netlist: String) -> Result<(), SimulationError> {
        self.start_with_source_path(config, netlist, None)
    }

    /// Start a simulation with the given configuration and source path.
    #[cfg(test)]
    fn start_with_source_path(
        &mut self,
        config: AnalysisConfig,
        netlist: String,
        source_path: Option<PathBuf>,
    ) -> Result<(), SimulationError> {
        self.start_request(
            SimulationRequest::Config(Box::new(config)),
            NetlistInput {
                measurement_references: Default::default(),
                data_files: Default::default(),
                netlist: netlist.into(),
                source_path,
                project_veriloga_runtimes: Default::default(),
                dependencies: Default::default(),
                environment: None,
                stream_transient_samples: false,
                execution_limits: rspice_core::ResourceLimits::default(),
                hdl_deck_directory: None,
            },
            crate::engine_services::TransientStateRole::default(),
        )
    }

    fn start_request(
        &mut self,
        request: SimulationRequest,
        input: NetlistInput,
        transient_states: crate::engine_services::TransientStateRole,
    ) -> Result<(), SimulationError> {
        if self.is_running() || self.has_unpolled_result() {
            return Err(SimulationError::AlreadyRunning);
        }

        // Reset state
        self.source_locator = Default::default();
        self.take_transient_checkpoint();
        self.take_task_transient_checkpoints();
        self.backends = rspice_core::backends::BackendRecorder::new();
        self.draws = rspice_core::statistical_draws::DrawRecorder::new();
        self.abort_flag.store(false, Ordering::SeqCst);
        match self.transient_samples.lock() {
            Ok(mut samples) => samples.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
        crate::engine_log::lock_queue(&self.engine_log).clear();
        {
            let mut progress = lock_progress(&self.progress, "SimulationRunner::start_request");
            *progress = SimulationProgress::new();
        }

        // Clone Arcs for the thread
        let progress = Arc::clone(&self.progress);
        let abort_flag = Arc::clone(&self.abort_flag);
        let transient_samples = input
            .stream_transient_samples
            .then(|| Arc::clone(&self.transient_samples));
        // A task before this one that ended late leaves its rows to nobody.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(partial) = &mut self.partial_transient {
            *partial = Arc::default();
        }
        #[cfg(target_arch = "wasm32")]
        let streamed_rows = {
            let start = transient_start(&request);
            if let Some(rows) = &mut self.streamed_rows {
                *rows = crate::streamed_rows::slot(start.unwrap_or(0.0));
            }
            self.streamed_rows
                .clone()
                .filter(|_| start.is_some() && input.stream_transient_samples)
        };
        #[cfg(not(target_arch = "wasm32"))]
        let live_segment = {
            *self.live_segment.lock().unwrap_or_else(|p| p.into_inner()) = None;
            input
                .stream_transient_samples
                .then(|| Arc::clone(&self.live_segment))
        };

        // Spawn simulation thread with real engine. Browser builds route
        // through the module worker so the egui UI thread stays responsive.
        // Former inline browser execution is deliberately not retained.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let streams = RunStreams {
                transient_checkpoint: Some(Arc::clone(&self.transient_checkpoint)),
                transient_checkpoint_log: Some(Arc::clone(&self.transient_checkpoint_log)),
                transient_samples,
                engine_log: Some(RunLogSink::queued(
                    Arc::clone(&self.engine_log),
                    request_asked_for_verbose(&request),
                )),
                transient_states: Some(crate::engine_services::TransientStateHandoff::new(
                    Arc::clone(&self.transient_states),
                    transient_states,
                )),
                backends: Some(self.backends.clone()),
                draws: Some(self.draws.clone()),
                storage_budget: self.storage_budget.clone(),
                run_drive: self.run_drive.clone(),
                live_segment,
                partial_transient: self
                    .partial_transient
                    .as_ref()
                    .filter(|_| transient_start(&request).is_some())
                    .map(crate::partial_transient::PartialTransient::of),
                hdl_run_files: Some(self.hdl_run_files.clone()),
                ..RunStreams::default()
            };
            let pool = self.task_pool()?;
            let handle = std::thread::spawn(move || match pool {
                Some(pool) => pool.install(|| {
                    run_simulation_thread(request, input, progress, abort_flag, streams)
                }),
                None => run_simulation_thread(request, input, progress, abort_flag, streams),
            });
            self.thread_handle = Some(handle);
        }
        // The worker executes in its own wasm instance, so a queue this side
        // of the boundary is not something its run can write: the worker-side
        // run posts each line across the contract and the UI handler pushes it
        // onto this runner's queue. A captured state stays on the worker's
        // side too: the task's role crosses with its request, and the worker
        // keeps the states a transient captured for the next task it runs.
        #[cfg(target_arch = "wasm32")]
        {
            wasm_worker::start_worker_request(
                &mut self.worker_handle,
                request,
                input,
                transient_states,
                wasm_worker::WorkerRequestChannels {
                    progress,
                    abort_flag,
                    transient_samples,
                    streamed_rows,
                    engine_log: Arc::clone(&self.engine_log),
                    transient_checkpoint: Arc::clone(&self.transient_checkpoint),
                    transient_checkpoint_log: Arc::clone(&self.transient_checkpoint_log),
                    backends: self.backends.clone(),
                    hdl_run_files: self.hdl_run_files.clone(),
                },
            )?;
        }
        Ok(())
    }

    /// The pool this runner's task solves in: the one a test gave its run,
    /// however many of its tasks solve at once, else the pool every task of a
    /// run shares when they share one; `None` solves it on its own thread.
    #[cfg(not(target_arch = "wasm32"))]
    fn task_pool(&self) -> Result<Option<Arc<rayon::ThreadPool>>, SimulationError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(pool) = &self.test_pool {
            return Ok(Some(Arc::clone(&pool.0)));
        }
        self.shared_pool.then(shared_task_pool).transpose()
    }
}

/// A runner let go of stops the task it started. Nothing can take that task's
/// result any more, and solving it on would hold a thread of the pool every
/// other run's tasks queue for until it finished.
#[cfg(not(target_arch = "wasm32"))]
impl Drop for SimulationRunner {
    fn drop(&mut self) {
        self.partial_transient = None;
        self.abort();
    }
}

/// The one pool of threads the tasks of a run solve in when several solve at
/// once, one thread a core, made the first time a run asks for it. A task's
/// own parallel work runs on the pool it is solved in, so the tasks of a run
/// and the work inside each share the machine's cores rather than each task
/// making threads of its own.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shared_task_pool() -> Result<Arc<rayon::ThreadPool>, SimulationError> {
    static POOL: std::sync::OnceLock<Result<Arc<rayon::ThreadPool>, String>> =
        std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let builder = rayon::ThreadPoolBuilder::new();
        // Nested AC joins previously exhausted a Windows debug worker
        // stack. Keep extra headroom for unoptimized solver frames.
        // Limit the extra reserve to this shared pool in debug builds.
        // On 28 logical cores that reserves 224 MiB, committed on demand.
        #[cfg(all(windows, debug_assertions))]
        let builder = {
            #[cfg(any(test, feature = "test-support"))]
            let reproduce = std::env::var_os("RSPICE_TEST_DEFAULT_STACK").as_deref()
                == Some(std::ffi::OsStr::new("1"));
            #[cfg(not(any(test, feature = "test-support")))]
            let reproduce = false;
            if reproduce {
                builder
            } else {
                builder.stack_size(8 * 1024 * 1024)
            }
        };
        let workers = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        #[cfg(any(test, feature = "test-support"))]
        let workers = std::env::var("RSPICE_TEST_TASK_THREADS")
            .ok()
            .and_then(|value| value.parse::<std::num::NonZeroUsize>().ok())
            .map_or(workers, std::num::NonZeroUsize::get);
        builder
            .num_threads(workers)
            .thread_name(|index| format!("rspice-task-{index}"))
            .build()
            .map(Arc::new)
            .map_err(|error| format!("the pool of task threads could not start: {error}"))
    })
    .clone()
    .map_err(SimulationError::InvalidConfig)
}

/// Do `work`, which is `doing` ("Building the netlist"), off the caller's
/// thread, and hand `answer` what it made: what a view starts while a run may
/// be going on, such as a page's netlist or a model's curves.
///
/// These jobs have threads of their own. A run fills the task pool with a
/// long solve to every core, and a job behind those would wait minutes for
/// one to end; here the system shares the cores between the two. Work that
/// panics ends alone: `answer` is told that it stopped, as it is when the
/// threads cannot be started.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_for_view<T: 'static>(
    doing: impl Into<String>,
    work: impl FnOnce() -> T + Send + 'static,
    answer: impl FnOnce(Result<T, String>) + Send + 'static,
) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let doing = doing.into();
    static POOL: std::sync::OnceLock<Result<rayon::ThreadPool, String>> =
        std::sync::OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let builder = rayon::ThreadPoolBuilder::new();
        // The headroom the task pool's solves have, for the same solver.
        #[cfg(all(windows, debug_assertions))]
        let builder = builder.stack_size(8 * 1024 * 1024);
        builder
            .thread_name(|index| format!("rspice-view-{index}"))
            .build()
            .map_err(|error| error.to_string())
    });
    match pool {
        Ok(pool) => pool.spawn(move || {
            let made = catch_unwind(AssertUnwindSafe(work))
                .map_err(|_| format!("{doing} stopped unexpectedly."));
            // rayon ends the program on a panic that leaves a spawned job.
            if catch_unwind(AssertUnwindSafe(|| answer(made))).is_err() {
                log::error!("{doing}: the answer could not be handed over");
            }
        }),
        Err(error) => answer(Err(format!("{doing} could not start: {error}"))),
    }
}

/// A pool of task threads a test sizes, for the runs it gives it to
/// ([`SimulationRunner::solve_in`]) in place of the pool every runner of the
/// process shares.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
#[derive(Clone)]
pub struct TestTaskPool(Arc<rayon::ThreadPool>);

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
impl TestTaskPool {
    /// A pool of `threads` threads.
    ///
    /// # Panics
    ///
    /// When the operating system refuses the threads.
    pub fn new(threads: usize) -> Self {
        Self(Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .thread_name(|index| format!("rspice-test-task-{index}"))
                .build()
                .unwrap_or_else(|error| panic!("the test's task threads could not start: {error}")),
        ))
    }

    /// Hold every thread of the pool until the hold is let go. A task given
    /// the pool waits to solve until then, its runner running, so a test can
    /// act on a run whose tasks are mid-run however fast the machine is.
    /// Taking it waits until every thread of the pool is free to hold.
    #[must_use = "the pool is held only until the hold is let go"]
    pub fn hold(&self) -> TaskPoolHold {
        let threads = self.0.current_num_threads();
        let taken = Arc::new(std::sync::Barrier::new(threads + 1));
        let released = Arc::new(std::sync::Barrier::new(threads + 1));
        for _ in 0..threads {
            let taken = Arc::clone(&taken);
            let released = Arc::clone(&released);
            self.0.spawn(move || {
                taken.wait();
                released.wait();
            });
        }
        // Each thread holds before any task can be given the pool.
        taken.wait();
        TaskPoolHold(released)
    }
}

/// Every thread of a [`TestTaskPool`] held, until this is let go.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
pub struct TaskPoolHold(Arc<std::sync::Barrier>);

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
impl Drop for TaskPoolHold {
    fn drop(&mut self) {
        self.0.wait();
    }
}

/// The request and input a resolved task runs as, on this host's engine
/// thread or in the browser's worker.
pub(crate) fn prepared_request(
    dispatch: ResolvedTaskDispatch,
    stream_transient_samples: bool,
) -> (SimulationRequest, NetlistInput) {
    let crate::execution::RunnerParts {
        task,
        executable_netlist,
        project_veriloga_runtimes,
        measurement_references,
        data_files,
        hdl_deck_directory,
        dependencies,
        environment,
        execution_limits,
    } = dispatch.into_runner_parts();
    // A configuration carries none of the options, so a task that states one
    // goes as its specification even where it also has a configuration.
    let request = match task.config {
        Some(config) if task.spec_options.is_empty() => SimulationRequest::Config(Box::new(config)),
        _ => SimulationRequest::Spec {
            spec: Box::new(task.spec),
            options: Box::new(task.spec_options),
        },
    };
    let input = NetlistInput {
        netlist: executable_netlist,
        source_path: None,
        hdl_deck_directory,
        project_veriloga_runtimes,
        measurement_references,
        data_files,
        dependencies,
        environment,
        stream_transient_samples,
        execution_limits,
    };
    (request, input)
}

/// Whether this request asked the engine to trace its solve.
///
/// Read off the request rather than threaded separately, because the request
/// *is* where the switch lives: the HB and PSS forms author `verbose` into
/// their specification, and a manual deck authors it into the same field
/// through `VERBOSE=`. Other requests publish receipts without enabling the
/// solver trace.
#[cfg(any(not(target_arch = "wasm32"), feature = "browser-worker", test))]
pub(in crate::runner) fn request_asked_for_verbose(request: &SimulationRequest) -> bool {
    match request {
        SimulationRequest::Config(_) => false,
        SimulationRequest::Spec { spec, .. } => match spec.as_ref() {
            AnalysisSpec::Pss { verbose, .. } | AnalysisSpec::HarmonicBalance { verbose, .. } => {
                *verbose
            }
            _ => false,
        },
    }
}

/// Where the result of `request` starts, when it is one transient, whose rows are the whole of
/// its result.
fn transient_start(request: &SimulationRequest) -> Option<f64> {
    match request {
        SimulationRequest::Config(config) => match config.as_ref() {
            AnalysisConfig::Transient(config) => Some(config.start_time),
            _ => None,
        },
        SimulationRequest::Spec { spec, .. } => match spec.as_ref() {
            AnalysisSpec::Transient { start_time, .. } => Some(*start_time),
            _ => None,
        },
    }
}

/// Everything a run publishes while it is still running, other than progress.
///
/// One parameter rather than four: the two observers exist for the browser
/// worker, which has no shared memory to write a queue in, and the two queues
/// exist for the native run, which does. Every future stream belongs here for
/// the same reason.
#[derive(Default)]
pub(in crate::runner) struct RunStreams {
    pub(in crate::runner) progress_observer: Option<ProgressObserver>,
    pub(in crate::runner) transient_samples: Option<Arc<Mutex<LiveTransientQueue>>>,
    pub(in crate::runner) transient_sample_observer: Option<TransientSampleObserver>,
    pub(in crate::runner) engine_log: Option<RunLogSink>,
    pub(in crate::runner) transient_checkpoint:
        Option<crate::transient_checkpoint::CheckpointQueue>,
    pub(in crate::runner) transient_checkpoint_log:
        Option<crate::transient_checkpoint::CheckpointLog>,
    pub(in crate::runner) transient_checkpoint_observer:
        Option<crate::transient_checkpoint::CheckpointObserver>,
    pub(in crate::runner) transient_states: Option<crate::engine_services::TransientStateHandoff>,
    /// Where the run records which code ran it.
    pub(in crate::runner) backends: Option<rspice_core::backends::BackendRecorder>,
    /// Where the run records what it drew.
    pub(in crate::runner) draws: Option<rspice_core::statistical_draws::DrawRecorder>,
    /// The storage budget the run's transients write their results stores against.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::runner) storage_budget: Option<Arc<crate::results_store::StorageBudget>>,
    /// The drive the run's transients write to, and the guard that pauses them at its reserve.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::runner) run_drive: Option<crate::results_store::RunDrive>,
    /// Where the run's transients name the segment they write while they write it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::runner) live_segment: Option<crate::results_store::LiveSegmentSlot>,
    /// Where the run's transient leaves the rows it had if it is stopped or fails.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::runner) partial_transient: Option<crate::partial_transient::PartialTransient>,
    /// The record of the files the run's analyses wrote, shared by every
    /// engine the task builds; `None` gives the task one of its own.
    pub(in crate::runner) hdl_run_files: Option<rspice_core::config::HdlRunFiles>,
}

fn lock_progress<'a>(
    progress: &'a Arc<Mutex<SimulationProgress>>,
    context: &str,
) -> MutexGuard<'a, SimulationProgress> {
    match progress.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            log::warn!(
                "Recovered poisoned simulation-progress lock in runner ({})",
                context
            );
            poisoned.into_inner()
        }
    }
}

pub(in crate::runner) type ProgressObserver = fn(&SimulationProgress);

fn notify_progress(progress: &SimulationProgress, observer: Option<ProgressObserver>) {
    if let Some(observer) = observer {
        observer(progress);
    }
}

/// Bridges the engine's abort/progress hook onto the runner's shared state:
/// polls the UI abort flag and folds the reported completed fraction back
/// into the status line at the engine's abort-poll cadence.
struct RunnerSignal {
    abort_flag: Arc<AtomicBool>,
    progress: Arc<Mutex<SimulationProgress>>,
    progress_observer: Option<ProgressObserver>,
    live_transient: LiveTransientPublisher,
    /// What the analysis itself reports under: the status the run returns to once its circuit
    /// stands, and again once its operating point does.
    analysis_status: SimulationStatus,
}

impl RunnerSignal {
    /// The status that says what the run is doing in `phase`.
    fn phase_status(&self, phase: rspice_core::EnginePhase) -> SimulationStatus {
        use rspice_core::EnginePhase;
        match phase {
            EnginePhase::Flattening => SimulationStatus::Flattening,
            EnginePhase::Preparing { devices } => SimulationStatus::Preparing { devices },
            EnginePhase::OperatingPoint => SimulationStatus::DcOperatingPoint,
            EnginePhase::Analysis => self.analysis_status.clone(),
            EnginePhase::Finishing => SimulationStatus::Finishing,
        }
    }
}

impl rspice_core::abort_signal::AbortSignal for RunnerSignal {
    fn is_aborted(&self) -> bool {
        self.abort_flag.load(Ordering::SeqCst)
    }

    fn observe_progress(&self, fraction: f64) {
        let mut p = lock_progress(&self.progress, "observe_progress");
        // Progress is the analysis's: a run still named by an earlier stage when the analysis
        // reports some has moved on to the analysis.
        if fraction > 0.0
            && matches!(
                p.status,
                SimulationStatus::Parsing
                    | SimulationStatus::Flattening
                    | SimulationStatus::Preparing { .. }
            )
        {
            p.update_status(self.analysis_status.clone());
        }
        p.observe_engine_fraction(fraction);
        notify_progress(&p, self.progress_observer);
    }

    fn observe_phase(&self, phase: rspice_core::EnginePhase) {
        let mut p = lock_progress(&self.progress, "observe_phase");
        p.update_status(self.phase_status(phase));
        notify_progress(&p, self.progress_observer);
    }

    fn observe_transient_sample(&self, sample: rspice_core::abort_signal::TransientSample<'_>) {
        self.live_transient.observe(sample);
    }
}

fn initial_status_for_request(request: &SimulationRequest) -> SimulationStatus {
    match request {
        SimulationRequest::Config(config) => match config.as_ref() {
            AnalysisConfig::DcOp(_) => SimulationStatus::DcOperatingPoint,
            AnalysisConfig::DcSweep(dc) => SimulationStatus::DcSweep {
                source: dc.source.clone(),
                progress: 0.0,
            },
            AnalysisConfig::Transient(tran) => SimulationStatus::Transient {
                time: 0.0,
                stop_time: tran.stop_time,
            },
            AnalysisConfig::Ac(ac) => SimulationStatus::AcAnalysis {
                freq: ac.start_freq,
                stop_freq: ac.stop_freq,
            },
            AnalysisConfig::Noise(noise) => SimulationStatus::NoiseAnalysis {
                freq: noise.start_freq,
                stop_freq: noise.stop_freq,
            },
            AnalysisConfig::PoleZero(_) => SimulationStatus::PoleZero,
            AnalysisConfig::Sensitivity(_) => SimulationStatus::Sensitivity,
        },
        SimulationRequest::Spec { spec, options } => initial_status_for_spec(spec, options),
    }
}

fn initial_status_for_spec(
    spec: &AnalysisSpec,
    options: &SpecExecutionOptions,
) -> SimulationStatus {
    match spec {
        AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. } => SimulationStatus::DcOperatingPoint,
        AnalysisSpec::DcSweep { source_name, .. } => SimulationStatus::DcSweep {
            source: source_name.clone(),
            progress: 0.0,
        },
        AnalysisSpec::Transient { stop_time, .. } => SimulationStatus::Transient {
            time: 0.0,
            stop_time: *stop_time,
        },
        AnalysisSpec::Ac {
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisSpec::Disto {
            start_freq,
            stop_freq,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: *start_freq,
            stop_freq: *stop_freq,
        },
        AnalysisSpec::AcData { frequencies, .. } => SimulationStatus::AcAnalysis {
            freq: frequencies.first().copied().unwrap_or(0.0),
            stop_freq: frequencies.last().copied().unwrap_or(0.0),
        },
        AnalysisSpec::Noise {
            start_freq,
            stop_freq,
            ..
        } => SimulationStatus::NoiseAnalysis {
            freq: *start_freq,
            stop_freq: *stop_freq,
        },
        AnalysisSpec::Pss {
            fundamental_freq,
            method,
            num_harmonics,
            ..
        } => match method {
            rspice_simulation_contract::analysis_spec::PssMethod::Shooting => {
                SimulationStatus::Transient {
                    time: 0.0,
                    stop_time: positive_period(*fundamental_freq),
                }
            }
            rspice_simulation_contract::analysis_spec::PssMethod::HarmonicBalance => {
                SimulationStatus::AcAnalysis {
                    freq: *fundamental_freq,
                    stop_freq: *fundamental_freq * (*num_harmonics).max(1) as f64,
                }
            }
        },
        // The spectrum reads a state that already converged, so its progress
        // is a frequency sweep over the retained harmonics, not a solve. The
        // fundamental is not known until the artifact is opened; report the
        // harmonic index range instead of inventing a frequency.
        AnalysisSpec::PssSpectrum { num_harmonics } => SimulationStatus::AcAnalysis {
            freq: 1.0,
            stop_freq: (*num_harmonics).max(1) as f64,
        },
        AnalysisSpec::HarmonicBalance { tones, .. } => SimulationStatus::AcAnalysis {
            freq: tones.first().map(|tone| tone.frequency).unwrap_or(1.0),
            stop_freq: tones
                .iter()
                .map(|tone| tone.frequency * tone.harmonics.max(1) as f64)
                .fold(1.0, f64::max),
        },
        AnalysisSpec::Tf { .. } => SimulationStatus::DcOperatingPoint,
        AnalysisSpec::Sensitivity { .. } => SimulationStatus::Sensitivity,
        AnalysisSpec::PoleZero { .. } => SimulationStatus::PoleZero,
        AnalysisSpec::Pac | AnalysisSpec::Hbac => {
            let pac = options.pac.as_ref().cloned().unwrap_or_default();
            SimulationStatus::AcAnalysis {
                freq: pac.start_freq,
                stop_freq: pac.stop_freq,
            }
        }
        AnalysisSpec::Pnoise => {
            let pnoise = options.pnoise.as_ref().cloned().unwrap_or_default();
            SimulationStatus::NoiseAnalysis {
                freq: pnoise.start_freq,
                stop_freq: pnoise.stop_freq,
            }
        }
        AnalysisSpec::Pxf => {
            let pxf = options.pxf.as_ref().cloned().unwrap_or_default();
            SimulationStatus::AcAnalysis {
                freq: pxf.start_freq,
                stop_freq: pxf.stop_freq,
            }
        }
        AnalysisSpec::Stb {
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisSpec::Hbstb {
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisSpec::Pstb {
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisSpec::SParameter {
            start_freq,
            stop_freq,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: *start_freq,
            stop_freq: *stop_freq,
        },
        AnalysisSpec::MonteCarlo { .. } => SimulationStatus::PostProcessing,
        AnalysisSpec::Parametric => SimulationStatus::DcSweep {
            source: if options.temp.is_some() {
                "TEMP".to_string()
            } else {
                "STEP".to_string()
            },
            progress: 0.0,
        },
        AnalysisSpec::Optimization { .. } => SimulationStatus::PostProcessing,
        AnalysisSpec::Envelope { stop_time, .. } => SimulationStatus::Transient {
            time: 0.0,
            stop_time: *stop_time,
        },
        AnalysisSpec::Fourier {
            fundamental_freq,
            num_harmonics,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: *fundamental_freq,
            stop_freq: *fundamental_freq * (*num_harmonics).max(1) as f64,
        },
        // The spectrum the transient already computed is selected, not solved.
        // Its band is stated in bins, because the bin width depends on the
        // record the engine actually retained and is only known once the
        // artifact is open.
        AnalysisSpec::Fft { request } => SimulationStatus::AcAnalysis {
            freq: 0.0,
            stop_freq: (request.points / 2) as f64,
        },
        AnalysisSpec::Qpss { tones, .. } => SimulationStatus::AcAnalysis {
            freq: tones.first().map_or(0.0, |tone| tone.frequency),
            stop_freq: tones.iter().map(|tone| tone.frequency).fold(0.0, f64::max),
        },
        AnalysisSpec::Hbsp {
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisSpec::Psp {
            start_freq,
            stop_freq,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: *start_freq,
            stop_freq: *stop_freq,
        },
        AnalysisSpec::Qpac {
            start_freq,
            stop_freq,
            controls,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: controls
                .explicit_offsets
                .as_ref()
                .and_then(|v| v.first().copied())
                .unwrap_or(*start_freq),
            stop_freq: controls
                .explicit_offsets
                .as_ref()
                .and_then(|v| v.last().copied())
                .unwrap_or(*stop_freq),
        },
        AnalysisSpec::Qpsp {
            start_freq,
            stop_freq,
            controls,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: controls
                .explicit_offsets
                .as_ref()
                .and_then(|v| v.first().copied())
                .unwrap_or(*start_freq),
            stop_freq: controls
                .explicit_offsets
                .as_ref()
                .and_then(|v| v.last().copied())
                .unwrap_or(*stop_freq),
        },
        AnalysisSpec::Qpxf {
            start_freq,
            stop_freq,
            controls,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: controls
                .explicit_frequencies
                .as_ref()
                .and_then(|v| v.first().copied())
                .unwrap_or(*start_freq),
            stop_freq: controls
                .explicit_frequencies
                .as_ref()
                .and_then(|v| v.last().copied())
                .unwrap_or(*stop_freq),
        },
        AnalysisSpec::Hbnoise {
            start_freq,
            stop_freq,
            ..
        } => SimulationStatus::NoiseAnalysis {
            freq: *start_freq,
            stop_freq: *stop_freq,
        },
        AnalysisSpec::Qpnoise {
            start_freq,
            stop_freq,
            controls,
            ..
        } => SimulationStatus::NoiseAnalysis {
            freq: controls
                .explicit_frequencies
                .as_ref()
                .and_then(|v| v.first().copied())
                .unwrap_or(*start_freq),
            stop_freq: controls
                .explicit_frequencies
                .as_ref()
                .and_then(|v| v.last().copied())
                .unwrap_or(*stop_freq),
        },
        AnalysisSpec::TransientNoise { stop_time, .. } => SimulationStatus::Transient {
            time: 0.0,
            stop_time: *stop_time,
        },
        // What it solves: one nominal operating point, then two more per
        // statistical variable. `PostProcessing` described a kind that never
        // reached a solver.
        AnalysisSpec::DcMismatch { .. } => SimulationStatus::DcOperatingPoint,
        // An operating point and an AC sweep per displaced design.
        AnalysisSpec::AcMismatch {
            start_freq,
            stop_freq,
            ..
        } => SimulationStatus::AcAnalysis {
            freq: *start_freq,
            stop_freq: *stop_freq,
        },
    }
}

fn positive_period(frequency: f64) -> f64 {
    if frequency > 0.0 {
        1.0 / frequency
    } else {
        0.0
    }
}

/// Optional diagnostics for tasks still in flight when a test process exits abnormally.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
struct TaskTrace(std::path::PathBuf);
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
impl TaskTrace {
    // Each task has a separate file, including work stolen by a worker
    // already inside a solve. Only unfinished tasks survive process abort.
    fn start(input: &NetlistInput, request: &SimulationRequest) -> Option<Self> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::var_os("RSPICE_TASK_TRACE")?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::path::PathBuf::from(root).join(format!("task-{}-{id}.txt", std::process::id()));
        let name = std::thread::current();
        let trace = Self(path);
        trace.phase(&format!(
            "{} · {:?} · {} bytes · preparing",
            name.name().unwrap_or("worker"),
            initial_status_for_request(request),
            input.netlist.len()
        ));
        Some(trace)
    }
    fn phase(&self, phase: &str) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
        {
            let _ = writeln!(file, "{phase}");
        }
    }
}
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
impl Drop for TaskTrace {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Simulation execution in background thread
///
/// Runs the actual rspice-core simulation engine.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn run_simulation_thread(
    request: SimulationRequest,
    input: NetlistInput,
    progress: Arc<Mutex<SimulationProgress>>,
    abort_flag: Arc<AtomicBool>,
    streams: RunStreams,
) -> Result<SimulationResult, SimulationError> {
    run_simulation_thread_with_progress_observer(request, input, progress, abort_flag, streams)
}

pub(in crate::runner) fn run_simulation_thread_with_progress_observer(
    request: SimulationRequest,
    input: NetlistInput,
    progress: Arc<Mutex<SimulationProgress>>,
    abort_flag: Arc<AtomicBool>,
    streams: RunStreams,
) -> Result<SimulationResult, SimulationError> {
    use super::engine_bridge::EngineBridge;

    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
    let trace = TaskTrace::start(&input, &request);
    let RunStreams {
        progress_observer,
        transient_samples,
        transient_sample_observer,
        engine_log,
        transient_checkpoint,
        transient_checkpoint_log,
        transient_checkpoint_observer,
        transient_states,
        backends,
        draws,
        #[cfg(not(target_arch = "wasm32"))]
        storage_budget,
        #[cfg(not(target_arch = "wasm32"))]
        run_drive,
        #[cfg(not(target_arch = "wasm32"))]
        live_segment,
        #[cfg(not(target_arch = "wasm32"))]
        partial_transient,
        hdl_run_files,
    } = streams;

    // Whatever the engine logs from here on belongs to this run, and only to
    // it: the guard is removed on every exit path below, including a panic
    // unwinding out of the solver.
    let _engine_log = engine_log.map(crate::engine_log::install);
    // The states this run captures for its state cards, or the one it reads.
    let _transient_states =
        transient_states.map(crate::engine_services::install_transient_state_handoff);
    // Every circuit the run builds, on any thread it hands work to, records
    // which code runs it here.
    let _backends = backends
        .as_ref()
        .map(rspice_core::backends::BackendRecorder::install);
    // And what it draws, where it draws it.
    let _draws = draws
        .as_ref()
        .map(rspice_core::statistical_draws::DrawRecorder::install);
    // Every results store the run writes counts against its plan's storage budget.
    #[cfg(not(target_arch = "wasm32"))]
    let _storage_budget = storage_budget.map(crate::results_store::install_storage_budget);
    // Every results store the run writes pauses at its drive's reserve, until it resumes or the
    // run is stopped.
    #[cfg(not(target_arch = "wasm32"))]
    let _run_drive = run_drive.map(|drive| {
        let stopped = Arc::clone(&abort_flag);
        crate::results_store::install_run_drive(
            drive,
            Arc::new(move || stopped.load(Ordering::SeqCst)),
        )
    });
    // The run's transients name the segment they write, for the host to draw from while they run.
    #[cfg(not(target_arch = "wasm32"))]
    let _live_segment = live_segment.map(crate::results_store::install_live_segment);
    // And leave it their rows if they end without a result.
    #[cfg(not(target_arch = "wasm32"))]
    let _partial_transient = partial_transient.map(crate::partial_transient::install);

    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
    if let Some(task) = &trace {
        task.phase("parsing");
    }
    // Update status: parsing
    {
        let mut p = lock_progress(&progress, "run_simulation_thread(parse)");
        p.update_status(SimulationStatus::Parsing);
        notify_progress(&p, progress_observer);
    }

    // Check for abort
    if abort_flag.load(Ordering::SeqCst) {
        let mut p = lock_progress(&progress, "run_simulation_thread(abort-after-parse)");
        p.abort();
        notify_progress(&p, progress_observer);
        return Err(SimulationError::Aborted);
    }

    // Held to the end of the run: an analysis rebuilds its circuit as often
    // as it needs to, and each build reads the sources installed here.
    let _veriloga = input.project_veriloga_runtimes.install().map_err(|error| {
        SimulationError::CircuitError(format!(
            "Could not install prepared project Verilog-A runtimes: {error}"
        ))
    })?;
    // Likewise the data files its code models read, as preparation read them.
    let _data_files = input
        .data_files
        .hold(input.execution_limits)
        .map_err(|error| {
            SimulationError::CircuitError(format!(
                "Could not install the code-model data files kept with the run: {error}"
            ))
        })?;

    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
    if let Some(task) = &trace {
        task.phase("dispatching analysis");
    }
    if let SimulationRequest::Spec { spec, .. } = &request
        && let Some(reason) =
            crate::execution::execution_resource_policy_blocker(spec, input.execution_limits)
    {
        return Err(SimulationError::InvalidConfig(reason.into()));
    }

    // Create engine bridge
    // The source is already expanded; root admission was checked in preflight.
    let mut limits = input.execution_limits;
    limits.max_netlist_bytes = limits.max_expanded_source_bytes;
    let bridge = EngineBridge::new()
        .with_resource_limits(limits)
        .with_hdl_run(hdl_run_files, input.hdl_deck_directory.clone())
        .with_run_log()
        .with_measurement_references(input.measurement_references.clone())
        // A transient carrying the plan's SOA limits judges them on its solve.
        .with_soa_checks(match &request {
            SimulationRequest::Spec { options, .. } => options.soa_checks.as_deref(),
            SimulationRequest::Config(_) => None,
        })
        // A transient whose plan keeps its points within a tolerance thins
        // its waveforms once it has solved.
        .with_compression(match &request {
            SimulationRequest::Spec { options, .. } => options.compression,
            SimulationRequest::Config(_) => None,
        });

    // The run reads its deck until the engine names the stage it has reached: flattening,
    // preparing its devices, an operating point, then the analysis, whose status it keeps here.
    let analysis_status = initial_status_for_request(&request);

    // Check for abort
    if abort_flag.load(Ordering::SeqCst) {
        let mut p = lock_progress(&progress, "run_simulation_thread(abort-before-execute)");
        p.abort();
        notify_progress(&p, progress_observer);
        return Err(SimulationError::Aborted);
    }

    let signal = RunnerSignal {
        abort_flag: abort_flag.clone(),
        progress: progress.clone(),
        progress_observer,
        live_transient: LiveTransientPublisher::new(transient_samples, transient_sample_observer),
        analysis_status,
    };

    let publish_transient_checkpoint = |bytes: &[u8]| {
        match (&transient_checkpoint, &transient_checkpoint_log) {
            (Some(queue), Some(log)) => {
                crate::transient_checkpoint::publish_checkpoint(queue, log, Arc::from(bytes));
            }
            (Some(queue), None) => {
                crate::transient_checkpoint::replace_checkpoint(queue, Arc::from(bytes));
            }
            (None, _) => {}
        }
        if let Some(observer) = &transient_checkpoint_observer {
            observer(bytes)?;
        }
        Ok(())
    };
    let transient_checkpoint_observer = (transient_checkpoint.is_some()
        || transient_checkpoint_observer.is_some())
    .then_some(&publish_transient_checkpoint as &crate::transient_checkpoint::BorrowedObserver<'_>);
    // A Verilog-A loop running inside one evaluation polls the same signal,
    // so Stop ends it too.
    let result = rspice_core::engine::with_loop_abort(&signal, || {
        Ok::<_, SimulationError>(match request {
            SimulationRequest::Config(config) => {
                input
                    .dependencies
                    .validate_for_config()
                    .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?;
                // Run simulation via engine bridge with abort support
                log::info!("Running simulation via engine bridge: {:?}", config);
                match bridge.run_with_abort_and_source_path_and_environment(
                    &config,
                    &input.netlist,
                    input.source_path.as_deref(),
                    input.environment,
                    &signal,
                ) {
                    Ok(r) => {
                        log::info!("Engine bridge returned successfully");
                        r
                    }
                    Err(e) => {
                        log::error!("Engine bridge error: {:?}", e);
                        return Err(e);
                    }
                }
            }
            SimulationRequest::Spec { spec, options } => {
                log::info!("Running simulation via spec path: {:?}", spec.run_type());
                spec::run_spec_request_in_context(
                    &bridge,
                    *spec,
                    *options,
                    spec::SpecExecutionContext {
                        netlist: &input.netlist,
                        source_path: input.source_path.as_deref(),
                        dependencies: &input.dependencies,
                        environment: input.environment,
                        abort_flag: &signal,
                        transient_checkpoint_observer,
                    },
                )?
            }
        })
    })?;
    // A deck keeping its waveforms in single precision has every analysis round what it keeps;
    // a transient's store rounded its own as it wrote them.
    let mut result = result;
    if crate::output_contract::engine_saves::deck_keeps_single_precision(&input.netlist) {
        result.keep_in_single_precision();
    }

    // Mark complete
    {
        let mut p = lock_progress(&progress, "run_simulation_thread(complete)");
        p.complete();
        notify_progress(&p, progress_observer);
    }

    log::info!("Simulation thread completed successfully");
    Ok(result)
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(all(target_arch = "wasm32", feature = "browser-worker"))]
pub use worker_contract::{
    cancel_prepared_wasm_jit_request_value, prepare_wasm_jit_request_value,
    run_prepared_wasm_jit_request_value, run_worker_request_value,
};

pub use crate::engine_services::{TfRunConfig, infer_tf_run_config};

#[cfg(test)]
mod tests {
    use super::*;

    /// A view's work is done while every thread of the pool runs solve in is
    /// busy, and work that panics answers that it stopped, with the threads
    /// going on to the next.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_views_work_waits_for_no_run_and_a_panic_in_it_ends_it_alone() {
        let busy = TestTaskPool(shared_task_pool().expect("the pool starts")).hold();
        let ask = |work: fn() -> u32| {
            let (told, asked) = std::sync::mpsc::channel();
            spawn_for_view("Building the netlist", work, move |made| {
                told.send(made).expect("the test waits");
            });
            asked
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("the work is answered")
        };
        assert_eq!(ask(|| 7), Ok(7));
        assert_eq!(
            ask(|| panic!("a fault")),
            Err("Building the netlist stopped unexpectedly.".to_owned())
        );
        assert_eq!(ask(|| 8), Ok(8));
        drop(busy);
    }

    /// Run one specification through the real runner and return what the
    /// engine logged while it ran.
    ///
    /// Deliberately `run_simulation_thread_with_progress_observer` and not a
    /// hand-installed sink: what is under test is that *the runner* installs
    /// one for the duration of a run, which is the whole of the bridge on this
    /// side.
    #[cfg(not(target_arch = "wasm32"))]
    fn engine_log_of_run(spec: AnalysisSpec, netlist: &str) -> Vec<EngineLogLine> {
        crate::engine_log::lock_queue(&sink_of_run(spec, netlist)).drain()
    }

    /// Install, once for this test binary, the logger a studio installs: one
    /// that offers every record to the run of the thread logging it.
    #[cfg(not(target_arch = "wasm32"))]
    fn offer_records_to_runs() {
        struct CaptureLogger;
        impl log::Log for CaptureLogger {
            fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
                crate::engine_log::admits(metadata)
            }
            fn log(&self, record: &log::Record<'_>) {
                crate::engine_log::offer(record);
            }
            fn flush(&self) {}
        }
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            log::set_logger(&CaptureLogger).expect("install runtime test logger");
            crate::engine_log::note_stderr_level(log::LevelFilter::Off);
        });
    }

    /// Run one specification through the real runner and return the queue
    /// its sink delivered to, lines and notices both.
    #[cfg(not(target_arch = "wasm32"))]
    fn sink_of_run(spec: AnalysisSpec, netlist: &str) -> Arc<Mutex<EngineLogQueue>> {
        offer_records_to_runs();
        let queue = Arc::new(Mutex::new(EngineLogQueue::default()));
        let verbose = request_asked_for_verbose(&SimulationRequest::Spec {
            spec: Box::new(spec.clone()),
            options: Box::new(SpecExecutionOptions::default()),
        });
        let dependencies = if matches!(spec, AnalysisSpec::HarmonicBalance { .. }) {
            super::pvt_point_evidence::op_dependencies(
                netlist,
                netlist,
                netlist,
                Default::default(),
            )
        } else {
            ResolvedExecutionDependencies::default()
        };
        let result = run_simulation_thread_with_progress_observer(
            SimulationRequest::Spec {
                spec: Box::new(spec),
                options: Box::new(SpecExecutionOptions::default()),
            },
            NetlistInput {
                measurement_references: Default::default(),
                data_files: Default::default(),
                netlist: netlist.into(),
                source_path: None,
                project_veriloga_runtimes: Default::default(),
                dependencies,
                environment: None,
                stream_transient_samples: false,
                execution_limits: rspice_core::ResourceLimits::default(),
                hdl_deck_directory: None,
            },
            Arc::new(Mutex::new(SimulationProgress::default())),
            Arc::new(AtomicBool::new(false)),
            RunStreams {
                engine_log: Some(RunLogSink::queued(Arc::clone(&queue), verbose)),
                ..RunStreams::default()
            },
        );
        result.expect("the specification reaches the engine and converges");
        queue
    }

    /// A BSIM4 card whose head clamps `pbs` and then `pbsws`, two warnings in
    /// a row from one site.
    #[cfg(not(target_arch = "wasm32"))]
    const TWO_CLAMPS: &str = "BSIM4 clamp\n.param vg=1\nVD d 0 1\nVG g 0 {vg}\n\
                              M1 d g 0 0 nch L=1u W=10u\n\
                              .model nch nmos level=54 version=4.8 pbs=0.05 pbsws=0.05\n\
                              .op\n.end\n";

    /// The replacement of `parameter` among `notices`, and the delivered line
    /// it names.
    #[cfg(not(target_arch = "wasm32"))]
    fn clamp_and_its_line<'a>(
        notices: &'a [rspice_core::notice::RecordedNotice],
        lines: &'a [EngineLogLine],
        parameter: &str,
    ) -> (
        &'a rspice_core::notice::ParameterReplacement,
        &'a EngineLogLine,
    ) {
        use rspice_core::notice::EngineNotice;

        let (replacement, line) = notices
            .iter()
            .find_map(|recorded| match &recorded.notice {
                EngineNotice::ParameterReplaced(replacement)
                    if replacement.parameter == parameter =>
                {
                    Some((replacement, recorded.line))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("the {parameter} clamp is delivered: {notices:#?}"));
        let stated = lines
            .iter()
            .find(|delivered| delivered.ordinal.is_some() && delivered.ordinal == line)
            .unwrap_or_else(|| {
                panic!("the {parameter} clamp names a delivered line {line:?}: {lines:#?}")
            });
        (replacement, stated)
    }

    /// The runner hands over what a run raised as well as what it logged:
    /// the clamp of the card's `pbs` arrives as a notice naming the card and
    /// the element that bound it, delivered once the run has ended. Each of
    /// two clamps raised in a row names the line the run delivered for its
    /// own warning.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_run_delivers_the_notices_it_raised_with_its_lines() {
        use rspice_core::notice::ParameterScope;

        let queue = sink_of_run(AnalysisSpec::dc_op(), TWO_CLAMPS);
        let notices = crate::engine_log::lock_queue(&queue).drain_notices();
        let lines = crate::engine_log::lock_queue(&queue).drain();
        let (pbs, _) = clamp_and_its_line(&notices, &lines, "pbs");
        assert_eq!(pbs.scope, ParameterScope::Model);
        assert!(
            pbs.element
                .as_deref()
                .is_some_and(|element| element.eq_ignore_ascii_case("M1"))
        );
        for parameter in ["pbs", "pbsws"] {
            let (_, stated) = clamp_and_its_line(&notices, &lines, parameter);
            assert_eq!(
                stated.message,
                format!("BSIM4: given {parameter} is less than 0.1; set to 0.1")
            );
        }
        assert!(
            crate::engine_log::lock_queue(&queue)
                .drain_notices()
                .is_empty(),
            "a notice is delivered once"
        );
    }

    /// A Monte Carlo run solves its samples on worker threads, each entered
    /// in the run's scope. A clamp raised there names the line delivered for
    /// its own warning, which says which sample raised it; two clamps raised
    /// in a row on the same worker each name their own.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_clamp_raised_on_a_monte_carlo_worker_names_its_own_line() {
        use rspice_core::engine::{Engine, SimulationConfig};

        offer_records_to_runs();
        let netlist =
            rspice_core::netlist::parse_netlist(TWO_CLAMPS).expect("the BSIM4 deck parses");
        let mut config = SimulationConfig::default();
        config.resource_limits.max_parallel_workers = 4;
        let queue = Arc::new(Mutex::new(EngineLogQueue::default()));
        {
            let _run = crate::engine_log::install(RunLogSink::queued(Arc::clone(&queue), false));
            Engine::new(config)
                .run_monte_carlo(&netlist, 4, 7)
                .expect("every sample solves");
        }
        let notices = crate::engine_log::lock_queue(&queue).drain_notices();
        let lines = crate::engine_log::lock_queue(&queue).drain();
        for parameter in ["pbs", "pbsws"] {
            let (_, stated) = clamp_and_its_line(&notices, &lines, parameter);
            // The site's last shown warning carries the suppression notice
            // after the same words.
            let said = format!(": BSIM4: given {parameter} is less than 0.1; set to 0.1");
            assert!(
                stated.message.starts_with("sample ") && stated.message.contains(&said),
                "{parameter} names {:?}",
                stated.message
            );
        }
    }

    /// The receipt names numbers that exist nowhere else.
    ///
    /// How many device noise sources were installed, and the seed they were
    /// drawn from, are decided inside the engine while the run is building —
    /// the form states a requested seed, the engine states the one it used —
    /// and until a run's log reached the Console the only reader of that
    /// sentence was a stderr stream a windowed application never shows.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_transient_noise_run_states_its_receipt_in_the_console() {
        const DECK: &str = "transient noise divider\n\
                            V1 in 0 DC 1\n\
                            R1 in out 10k\n\
                            R2 out 0 10k\n\
                            .end\n";
        let spec = AnalysisSpec::TransientNoise {
            stop_time: 1.0e-6,
            step_time: 1.0e-9,
            start_time: 0.0,
            max_timestep: Some(1.0e-9),
            seed: Some(4_242),
            noise_fmax: 1.0e9,
            noise_fmin: None,
            scale: 1.0,
            uic: false,
        };
        // The deck the run executes is the card the Studio writes, spliced in
        // by the same builder the Analyses page displays.
        let card = crate::analysis_preparation::build_transient_noise_command(&spec)
            .expect("the specification writes its card");
        let deck = DECK.replace(".end\n", &format!("{card}\n.end\n"));

        let lines = engine_log_of_run(spec, &deck);
        let receipt = lines
            .iter()
            .find(|line| line.message.starts_with("Transient noise:"))
            .unwrap_or_else(|| {
                panic!(
                    "the run stated no transient-noise receipt: {:?}",
                    lines.iter().map(|line| &line.message).collect::<Vec<_>>()
                )
            });
        assert_eq!(
            receipt.severity,
            rspice_vocabulary::diagnostics::LogSeverity::Info
        );
        assert!(
            receipt.message.contains("from seed 4242"),
            "the receipt names the seed the form showed: {}",
            receipt.message
        );
        assert!(
            receipt.message.contains("device noise source(s)"),
            "the receipt counts what it injected: {}",
            receipt.message
        );
    }

    /// A digital testbench's `$display` reaches the run's log as the design's
    /// own words, and the run states the circuit it built once, although it
    /// elaborates it for the operating point and again for the transient.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_testbench_display_and_the_circuit_inventory_reach_the_run_log() {
        let directory =
            std::env::temp_dir().join(format!("rspice_runner_hdl_log_{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create the model directory");
        let model = directory.join("ticker.va");
        std::fs::write(
            &model,
            "`timescale 1ns/1ns\n\
             module ticker(p, n);\n\
             \x20 inout p, n;\n\
             \x20 electrical p, n;\n\
             \x20 reg clk;\n\
             \x20 integer count;\n\
             \x20 initial begin clk = 0; count = 0; end\n\
             \x20 always #5 clk = ~clk;\n\
             \x20 always @(posedge clk) begin count = count + 1; $display(\"edge %0d\", count); end\n\
             \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
             endmodule\n",
        )
        .expect("write the model");
        let deck = format!(
            "* testbench run log\nV1 a 0 1\nR1 a p 1k\nx1 p 0 ticker\n.va \"{}\" ticker\n.end\n",
            model.display().to_string().replace('\\', "/")
        );
        let lines = engine_log_of_run(
            AnalysisSpec::Transient {
                stop_time: 32e-9,
                step_time: 1e-9,
                start_time: 0.0,
                max_timestep: None,
                uic: false,
            },
            &deck,
        );
        let messages = || lines.iter().map(|line| &line.message).collect::<Vec<_>>();
        let edge = lines
            .iter()
            .find(|line| line.message.starts_with("edge 1"))
            .unwrap_or_else(|| {
                panic!(
                    "the testbench's display is not in the log: {:?}",
                    messages()
                )
            });
        assert_eq!(edge.origin, crate::engine_log::EngineLogOrigin::Hdl);
        assert_eq!(
            edge.severity,
            rspice_vocabulary::diagnostics::LogSeverity::Info
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.message.starts_with("Circuit: "))
                .count(),
            1,
            "{:?}",
            messages()
        );
    }

    /// A model the compiler accepted with a caveat says so in the run's log:
    /// a variable read before it is assigned keeps its value from the last
    /// accepted point, and the author must be told it does.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_verilog_a_compiler_warning_reaches_the_run_log() {
        let directory =
            std::env::temp_dir().join(format!("rspice_runner_va_log_{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create the model directory");
        let model = directory.join("keeper.va");
        std::fs::write(
            &model,
            "module keeper(p, n);\n\
             \x20 inout p, n;\n\
             \x20 electrical p, n;\n\
             \x20 integer steps;\n\
             \x20 analog begin\n\
             \x20   steps = steps + 1;\n\
             \x20   I(p, n) <+ V(p, n) / 1000.0;\n\
             \x20 end\n\
             endmodule\n",
        )
        .expect("write the model");
        let deck = format!(
            "* compiler warning run log\nV1 a 0 1\nR1 a p 1k\nx1 p 0 keeper\n.va \"{}\" keeper\n.end\n",
            model.display().to_string().replace('\\', "/")
        );
        let lines = engine_log_of_run(
            AnalysisSpec::Transient {
                stop_time: 10e-9,
                step_time: 1e-9,
                start_time: 0.0,
                max_timestep: None,
                uic: false,
            },
            &deck,
        );
        let finding = lines
            .iter()
            .find(|line| line.message.contains("[VA-SEM-RETAINED-VARIABLE]"))
            .unwrap_or_else(|| {
                panic!(
                    "the compiler's finding is not in the log: {:?}",
                    lines.iter().map(|line| &line.message).collect::<Vec<_>>()
                )
            });
        assert_eq!(finding.origin, crate::engine_log::EngineLogOrigin::VerilogA);
        assert_eq!(
            finding.severity,
            rspice_vocabulary::diagnostics::LogSeverity::Warning
        );
        assert!(
            finding
                .message
                .contains("Module `keeper` has 1 variable read before it is assigned"),
            "{}",
            finding.message
        );
    }

    /// A one-tone nonlinear HB solve traces its Newton iterations when the
    /// form asks for them, and traces nothing when it does not.
    ///
    /// The fixture requests Krylov corrections, whose iteration and residual
    /// traces are gated by `HbConfig::verbose`. Its sinusoidal drive requires
    /// nonlinear corrections after the explicit operating-point startup.
    ///
    /// The quiet half is the half that matters. `Debug` is what the engine
    /// writes its whole solver trace at, and the run that did not ask for it
    /// captures none of it — so the switch on the form is what decided, not
    /// the bridge deciding for everyone.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_hb_verbose_run_traces_its_newton_iterations_in_the_console() {
        const DECK: &str = "hb verbose diode\n\
                            VDRIVE in 0 DC 1 SIN(1 0.1 1MEG)\n\
                            R1 in out 100\n\
                            D1 out 0 DMOD\n\
                            .model DMOD D (IS=1u N=1.48)\n\
                            .end\n";
        let spec = |verbose| AnalysisSpec::HarmonicBalance {
            tones: vec![rspice_simulation_contract::analysis_spec::HbToneSpec::new(
                1.0e6, 1,
            )],
            reltol: 1.0e-6,
            abstol: 1.0e-12,
            max_iterations: 100,
            damping: 1.0,
            min_damping: 0.01,
            oversample: 2,
            collocation_points: None,
            max_mixing_order: Some(5),
            use_krylov: true,
            gmres_restart: 30,
            source_stepping: false,
            use_exact_jacobian: true,
            verbose,
        };

        let traced = engine_log_of_run(spec(true), DECK);
        let iterations = traced
            .iter()
            .filter(|line| line.severity == rspice_vocabulary::diagnostics::LogSeverity::Debug)
            .filter(|line| {
                line.message.starts_with("HB exact matrix-free solve:")
                    || line.message.starts_with("HB Krylov solve:")
            })
            .count();
        assert!(
            iterations >= 2,
            "a verbose HB solve traced {iterations} solver iterations: {:?}",
            traced.iter().map(|line| &line.message).collect::<Vec<_>>()
        );

        let quiet = engine_log_of_run(spec(false), DECK);
        assert!(
            quiet
                .iter()
                .all(|line| line.severity != rspice_vocabulary::diagnostics::LogSeverity::Debug),
            "an ordinary HB solve traced its solver anyway: {:?}",
            quiet.iter().map(|line| &line.message).collect::<Vec<_>>()
        );
    }

    /// Only the two analyses whose card carries `VERBOSE=` can ask for a trace.
    #[test]
    fn only_a_periodic_request_can_ask_the_engine_to_trace_itself() {
        let options = Box::new(SpecExecutionOptions::default());
        let spec = |spec| SimulationRequest::Spec {
            spec: Box::new(spec),
            options: options.clone(),
        };
        assert!(!request_asked_for_verbose(&SimulationRequest::Config(
            Box::new(AnalysisConfig::dc_op())
        )));
        assert!(!request_asked_for_verbose(&spec(AnalysisSpec::LegacyDcOp)));

        let pss = |verbose| AnalysisSpec::Pss {
            method: rspice_simulation_contract::analysis_spec::PssMethod::Shooting,
            fundamental_freq: 1.0e6,
            tone_sources: vec!["V1".to_owned()],
            tstab_periods: 20,
            points_per_period: 512,
            tolerance: 1.0e-7,
            oscillator_mode: false,
            oscillator_node: None,
            num_harmonics: 8,
            integration_method: None,
            tstab: 0.0,
            max_iterations: 100,
            abstol: 1.0e-12,
            damping: 1.0,
            max_period_change: 0.1,
            verbose,
        };
        assert!(!request_asked_for_verbose(&spec(pss(false))));
        assert!(request_asked_for_verbose(&spec(pss(true))));
    }

    #[test]
    fn poll_result_returns_pending_result_once() {
        let mut runner = SimulationRunner::new();

        runner
            .store_pending_result(Ok(SimulationResult::default()))
            .expect("stores pending result");

        let first = runner
            .poll_result()
            .expect("pending result should be delivered");
        assert!(matches!(
            first,
            Ok(SimulationResult::MeasurementsOnly { .. })
        ));
        assert!(
            runner.poll_result().is_none(),
            "pending result should be consumed"
        );
    }

    #[test]
    fn start_rejects_unpolled_pending_result() {
        let mut runner = SimulationRunner::new();

        runner
            .store_pending_result(Err(SimulationError::InvalidConfig(
                "inline failure".to_string(),
            )))
            .expect("stores pending error");

        let start_result = runner.start(AnalysisConfig::dc_op(), String::new());
        assert_eq!(start_result, Err(SimulationError::AlreadyRunning));

        let pending = runner
            .poll_result()
            .expect("pending error should remain available");
        assert!(matches!(
            pending,
            Err(SimulationError::InvalidConfig(message)) if message == "inline failure"
        ));
        assert!(
            runner.poll_result().is_none(),
            "pending error should be consumed"
        );
    }

    #[test]
    fn start_rejects_unpolled_finished_thread_result() {
        let mut runner = SimulationRunner::new();
        runner.thread_handle = Some(std::thread::spawn(|| Ok(SimulationResult::default())));
        while !runner
            .thread_handle
            .as_ref()
            .expect("thread handle is set")
            .is_finished()
        {
            std::thread::yield_now();
        }

        let start_result = runner.start(AnalysisConfig::dc_op(), String::new());
        assert_eq!(start_result, Err(SimulationError::AlreadyRunning));

        let pending = runner
            .poll_result()
            .expect("finished thread result should remain available")
            .expect("thread result should be ok");
        assert!(matches!(pending, SimulationResult::MeasurementsOnly { .. }));
        assert!(
            runner.poll_result().is_none(),
            "thread result should be consumed"
        );
    }

    #[test]
    fn design_replacement_reset_isolates_old_native_handles() {
        let mut runner = SimulationRunner::new();
        let old_abort = Arc::clone(&runner.abort_flag);
        let old_progress = Arc::clone(&runner.progress);

        runner.reset_for_design_replacement();

        assert!(
            old_abort.load(Ordering::SeqCst),
            "old worker handle should remain aborted"
        );
        assert!(
            !runner.is_aborted(),
            "future runs should start from a fresh abort flag"
        );
        assert!(!Arc::ptr_eq(&old_abort, &runner.abort_flag));
        assert!(!Arc::ptr_eq(&old_progress, &runner.progress));
    }

    #[test]
    fn initial_status_uses_specific_config_statuses() {
        let noise = SimulationRequest::Config(Box::new(AnalysisConfig::Noise(
            rspice_simulation_contract::config::NoiseAnalysisConfig {
                output_node: "out".to_string(),
                reference_node: "0".to_string(),
                input_source: "V1".to_string(),
                sweep_type: rspice_simulation_contract::config::FrequencySweep::Decade,
                num_points: 10,
                start_freq: 12.0,
                stop_freq: 34.0,
                ..rspice_simulation_contract::config::NoiseAnalysisConfig::default()
            },
        )));
        assert_eq!(
            initial_status_for_request(&noise),
            SimulationStatus::NoiseAnalysis {
                freq: 12.0,
                stop_freq: 34.0
            }
        );

        let pole_zero = SimulationRequest::Config(Box::new(AnalysisConfig::PoleZero(
            rspice_simulation_contract::config::PoleZeroConfig {
                input_node: "in".to_string(),
                input_ref: "0".to_string(),
                output_node: "out".to_string(),
                output_ref: "0".to_string(),
                transfer_type: "VOL".to_string(),
                analysis_type: rspice_simulation_contract::config::PzAnalysisType::PoleZero,
            },
        )));
        assert_eq!(
            initial_status_for_request(&pole_zero),
            SimulationStatus::PoleZero
        );

        let sensitivity = SimulationRequest::Config(Box::new(AnalysisConfig::Sensitivity(
            rspice_simulation_contract::config::SensitivityConfig {
                output_var: "V(out)".to_string(),
                ..Default::default()
            },
        )));
        assert_eq!(
            initial_status_for_request(&sensitivity),
            SimulationStatus::Sensitivity
        );
    }

    #[test]
    fn initial_status_uses_spec_execution_options_for_rf_analyses() {
        let tf = SimulationRequest::Spec {
            spec: Box::new(AnalysisSpec::Tf {
                sweep: None,
                input_source: "V1".to_owned(),
                output_expression: "V(out)".to_owned(),
                transfer_gain: true,
                input_resistance: true,
                output_resistance: true,
                normalization: rspice_simulation_contract::analysis_spec::TfNormalization::None,
                accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy::Balanced,
            }),
            options: Box::new(SpecExecutionOptions::default()),
        };
        assert_eq!(
            initial_status_for_request(&tf),
            SimulationStatus::DcOperatingPoint
        );

        let pnoise = SimulationRequest::Spec {
            spec: Box::new(AnalysisSpec::Pnoise),
            options: Box::new(SpecExecutionOptions {
                pnoise: Some(crate::periodic::PnoiseRunConfig {
                    start_freq: 3.0,
                    stop_freq: 30.0,
                    ..Default::default()
                }),
                ..Default::default()
            }),
        };
        assert_eq!(
            initial_status_for_request(&pnoise),
            SimulationStatus::NoiseAnalysis {
                freq: 3.0,
                stop_freq: 30.0
            }
        );
    }

    #[test]
    fn prepared_task_readiness_rejects_active_and_finished_unpolled_threads() {
        let mut runner = SimulationRunner::new();
        let (release_sender, release_receiver) = std::sync::mpsc::channel::<()>();
        runner.thread_handle = Some(std::thread::spawn(move || {
            release_receiver.recv().expect("release active worker");
            Err(SimulationError::Aborted)
        }));

        assert!(runner.is_running());
        assert!(!runner.can_accept_prepared_task());
        release_sender.send(()).expect("release worker");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while runner
            .thread_handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "test worker did not finish"
            );
            std::thread::yield_now();
        }

        assert!(!runner.is_running());
        assert!(runner.has_unpolled_result());
        assert!(!runner.can_accept_prepared_task());
        assert!(matches!(
            runner.poll_result(),
            Some(Err(SimulationError::Aborted))
        ));
        assert!(runner.can_accept_prepared_task());
    }
}
