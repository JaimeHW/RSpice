//! Preflight's checks, run preparation and engine pass, off the UI thread.
//!
//! A Run press checks the design, collects what stops the run, prepares the
//! run it would dispatch (every point's deck generated, its models
//! materialized, its saved outputs bound against a parse of the deck) and then
//! has the engine build each of those decks, without solving, to learn what it
//! refuses there. On a design of tens of thousands of parts the checks alone
//! cost far more than a frame, and on a PDK design with a multi-point run set
//! each later stage costs seconds even in release, so none of them runs inside
//! the frame that took the press.
//!
//! The press only copies what the pass reads; one worker checks that copy,
//! prepares the run from it and then builds the decks it prepared, in order.
//! The frame loop polls it, the status line states the stage and how far it
//! has got, and Stop cancels any stage: the design check and the collection
//! ask between parts, rules, cellviews and sections, preparation and the
//! engine between points and decks. A design check the worker had finished when the
//! pass stopped is still handed to the session. In the browser the worker
//! runs inline, so there the press frame does every stage.
//!
//! The prepared run is retained for dispatch when the pipeline ends, and only
//! when nothing has dropped or replaced the retained run since the press: an
//! edit drops it at its own commit boundary, so a verdict that lands after one
//! describes inputs nobody will dispatch. It is retained with the identity of
//! the inputs frozen at the press, and dispatch runs this very run once that
//! identity still holds; see `run_inputs`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use super::prepared_run::FrozenRunPreparation;
use super::run_inputs::{RetainedRunInputs, RunInputIdentity, SourceFileAnswers};
use super::*;
use crate::simulation::execution::{
    DeckBuildProgress, DeckConverters, EngineCheck, EngineRefusal, PreparationError,
    PreparationProgress, PreparationStage, PreparedRunMetadata, PreparedRunSnapshot,
};
use crate::state::PreflightReport;
use rspice_app_state::workbench::app_state::design_checks::WorkedOutDesignCheck;
use rspice_app_state::workbench::app_state::model::{ModelFilesOnDisk, SlotFacts};
use rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt;

/// Which stage a pipeline is in, and how far it has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightStage {
    /// Checking the design and collecting what stops the run.
    Checking,
    /// Preparing the run. The total is zero until the run's points are known,
    /// and stays zero for a run that is not expanded to any.
    Preparing(PreparationProgress),
    /// The engine building the prepared run's decks.
    EngineChecking(DeckBuildProgress),
}

/// What a pass's checks before preparation found, on the copy of the
/// session's model its press took.
#[derive(Debug)]
pub struct LocalChecks {
    /// The report as those checks leave it: the revisions they inspected and
    /// what they found.
    pub report: PreflightReport,
    /// What the project's linked model files held on disk, which they were
    /// decided from, for the session to hold.
    pub model_files: ModelFilesOnDisk,
    /// The design check run on the way, for the session to publish.
    pub design_check: DesignCheckRun,
}

/// The design check a pass ran: `None` when a current check already
/// described the design, an error when the check could not run or was
/// stopped.
pub type DesignCheckRun = Option<Result<WorkedOutDesignCheck, String>>;

/// The checks a pass runs before preparation, over the copy of the session's
/// model its press took and what the session's features stated then.
#[derive(Clone, Copy)]
pub struct LocalCheckRun {
    /// Look at the model files on disk, then check the design, unless a
    /// current check already describes it, and publish both into the copy.
    pub check_design: fn(&mut Model, SlotFacts) -> DesignCheckRun,
    /// Collect what stops the run, from the copy as the check left it.
    /// `None` once the worker has been told to stop.
    pub collect: fn(&Model, SlotFacts) -> Option<PreflightReport>,
}

/// What the worker found.
enum WorkerVerdict {
    /// The checks before preparation found what stops the run.
    Blocked,
    NotPrepared(PreparationError),
    Checked {
        snapshot: Box<PreparedRunSnapshot>,
        check: EngineCheck,
        source_files: SourceFileAnswers,
    },
}

/// What the worker sends when it ends with a verdict.
struct WorkerReport {
    /// The report the checks before preparation collected, and what they read
    /// of the model files on disk, for a pass that ran them.
    local: Option<(PreflightReport, ModelFilesOnDisk)>,
    verdict: WorkerVerdict,
}

/// What a worker starts from.
enum Job {
    /// What preparing the run set reads, frozen at the press: how a test
    /// prepares a run without the checks before preparation.
    #[cfg(any(test, feature = "test-support"))]
    Prepare(Box<FrozenRunPreparation>),
    /// A copy of the session's model, checked before what preparation reads
    /// is frozen from it. The machine's memory is read at the press, as
    /// freezing there would read it.
    Check {
        model: Box<Model>,
        facts: SlotFacts,
        compilation: Option<ProjectCompileReceipt>,
        machine_memory: Option<rspice_simulation::execution::preparation::MachineMemory>,
        run: LocalCheckRun,
    },
}

/// A pipeline in flight.
pub(super) struct PendingPreflight {
    receiver: mpsc::Receiver<WorkerReport>,
    /// The design check, sent apart from the verdict as soon as it is
    /// finished, so the session keeps it when the pass is stopped.
    design_check: mpsc::Receiver<DesignCheckRun>,
    cancel: Arc<AtomicBool>,
    stage: Arc<Mutex<PreflightStage>>,
    /// The retained-run generation at the press.
    generation: u64,
    /// The identity of the inputs frozen at the press, which the prepared
    /// run is retained with and its dispatch checks.
    identity: RunInputIdentity,
}

/// How a pipeline ended.
#[derive(Debug)]
pub struct PreflightOutcome {
    /// What the checks before preparation found, for a pipeline that ran
    /// them and ended with a verdict.
    pub local: Option<LocalChecks>,
    pub verdict: PreflightVerdict,
    /// Whether nothing dropped or replaced the retained run since the press.
    /// When something did, the verdict describes inputs nobody will dispatch,
    /// and the prepared run was not retained.
    pub current: bool,
    /// The first input the run reads that no longer stands as it did at the
    /// press, named for the reader: an edit that drops no run, such as one
    /// to the rules, moves one too. `None` where every one stands.
    pub moved: Option<&'static str>,
}

#[derive(Debug)]
pub enum PreflightVerdict {
    /// The checks before preparation found what stops the run, so nothing
    /// was prepared.
    Blocked,
    /// Preparation refused the run.
    NotPrepared(PreparationError),
    /// The run was prepared, and retained when the outcome is current, and
    /// the engine refused what `refusals` lists. The decks it built insert
    /// `converters`.
    Checked {
        metadata: Box<PreparedRunMetadata>,
        refusals: Vec<EngineRefusal>,
        converters: Vec<DeckConverters>,
    },
    /// The worker ended without a verdict while the engine built the decks.
    NoVerdict,
}

fn set_stage(stage: &Mutex<PreflightStage>, now: PreflightStage) {
    if let Ok(mut stage) = stage.lock() {
        *stage = now;
    }
}

impl SimulationController {
    /// Freeze what preparing the run set reads, and start a worker that
    /// prepares it and then builds its decks, without the checks a press
    /// runs first. The retained run, and any pipeline still in flight, are
    /// dropped. Fails, starting nothing, when the configured root cannot be
    /// projected.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn start_preflight(&mut self, state: &impl RunHost) -> Result<(), PreparationError> {
        self.cancel_preflight();
        self.clear_prepared_run();
        let frozen = FrozenRunPreparation::freeze(state)?;
        self.spawn_preflight(state, Job::Prepare(Box::new(frozen)));
        Ok(())
    }

    /// Copy the session's model, and start a worker that runs `checks` over
    /// the copy and, when they find nothing that stops the run, prepares the
    /// run from the copy and builds its decks. The retained run, and any
    /// pipeline still in flight, are dropped. The press checks nothing.
    pub(crate) fn start_checked_preflight(&mut self, state: &impl RunHost, checks: LocalCheckRun) {
        self.cancel_preflight();
        self.clear_prepared_run();
        let job = Job::Check {
            model: Box::new(state.model().clone()),
            facts: state.slot_facts(),
            compilation: state.veriloga_compilation().cloned(),
            machine_memory: super::machine_memory::machine_memory(),
            run: checks,
        };
        self.spawn_preflight(state, job);
    }

    fn spawn_preflight(&mut self, state: &impl RunHost, job: Job) {
        let (sender, receiver) = mpsc::channel();
        let (checked, design_check) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(Mutex::new(match job {
            #[cfg(any(test, feature = "test-support"))]
            Job::Prepare(_) => PreflightStage::Preparing(PreparationProgress::default()),
            Job::Check { .. } => PreflightStage::Checking,
        }));
        let pending = PendingPreflight {
            receiver,
            design_check,
            cancel: Arc::clone(&cancel),
            stage: Arc::clone(&stage),
            generation: self.retained_run_generation,
            identity: RunInputIdentity::of_run_set(state),
        };
        #[cfg(any(test, feature = "test-support"))]
        let hooks = self.preflight_test_hooks.take_for_worker();
        spawn_or_inline(move || {
            // A constant function or a loop the preparation evaluates (a
            // generate bound, a parameter) polls the same flag, so a cancel
            // ends it too, as it ends the design checks and the walks of the
            // design's nets.
            rspice_core::engine::with_loop_abort(&cancel, || {
                rspice_design::interrupt::interruptible(&cancel, || {
                    let (local, frozen) = match job {
                        #[cfg(any(test, feature = "test-support"))]
                        Job::Prepare(frozen) => (None, Ok(*frozen)),
                        Job::Check {
                            mut model,
                            facts,
                            compilation,
                            machine_memory,
                            run,
                        } => {
                            #[cfg(any(test, feature = "test-support"))]
                            hooks.enter("checking");
                            if cancel.load(Ordering::Relaxed) {
                                return;
                            }
                            let _ = checked.send((run.check_design)(&mut model, facts));
                            let Some(report) = (run.collect)(&model, facts) else {
                                return;
                            };
                            if cancel.load(Ordering::Relaxed) {
                                return;
                            }
                            if !report.blockers.is_empty() {
                                let _ = sender.send(WorkerReport {
                                    local: Some((report, model.model_files_on_disk.clone())),
                                    verdict: WorkerVerdict::Blocked,
                                });
                                return;
                            }
                            let model_files = model.model_files_on_disk.clone();
                            let frozen = FrozenRunPreparation::freeze_model(
                                &model,
                                compilation,
                                machine_memory,
                            );
                            (Some((report, model_files)), frozen)
                        }
                    };
                    let frozen = match frozen {
                        Ok(frozen) => frozen,
                        Err(error) => {
                            let _ = sender.send(WorkerReport {
                                local,
                                verdict: WorkerVerdict::NotPrepared(error),
                            });
                            return;
                        }
                    };
                    set_stage(
                        &stage,
                        PreflightStage::Preparing(PreparationProgress::default()),
                    );
                    #[cfg(any(test, feature = "test-support"))]
                    hooks.enter("preparing");
                    let prepared = frozen.prepare(&cancel, &|progress| {
                        set_stage(&stage, PreflightStage::Preparing(progress));
                    });
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let verdict = match prepared {
                        Err(error) => WorkerVerdict::NotPrepared(error),
                        Ok((snapshot, source_files)) => {
                            set_stage(
                                &stage,
                                PreflightStage::EngineChecking(DeckBuildProgress::default()),
                            );
                            #[cfg(any(test, feature = "test-support"))]
                            hooks.enter("engine checking");
                            let check = snapshot.engine_check_reporting(&cancel, &|progress| {
                                set_stage(&stage, PreflightStage::EngineChecking(progress));
                            });
                            WorkerVerdict::Checked {
                                snapshot: Box::new(snapshot),
                                check,
                                source_files,
                            }
                        }
                    };
                    if !cancel.load(Ordering::Relaxed) {
                        let _ = sender.send(WorkerReport { local, verdict });
                    }
                });
            });
        });
        self.preflight = Some(pending);
    }

    /// The stage the pipeline in flight is in, or `None` when none is.
    pub fn preflight_stage(&self) -> Option<PreflightStage> {
        self.preflight.as_ref().map(|pending| {
            pending.stage.lock().map_or(
                PreflightStage::Preparing(PreparationProgress::default()),
                |stage| *stage,
            )
        })
    }

    /// Whether a pipeline is in flight, nothing has dropped or replaced the
    /// retained run since its press, and every input it froze is still the
    /// session's: the run it prepares would be retained when its verdict
    /// lands, and its dispatch would not refuse it. A rule deck or a waiver
    /// edited in flight moves no revision and drops no run, so only the
    /// inputs themselves say so.
    pub(crate) fn preflight_is_current(&self, state: &impl RunHost) -> bool {
        self.preflight.as_ref().is_some_and(|pending| {
            pending.generation == self.retained_run_generation
                && pending.identity.run_set_moved_in(state).is_none()
        })
    }

    /// The first input the pipeline in flight froze that the session no
    /// longer holds as it was, named for the reader.
    pub(crate) fn preflight_moved_in(&self, state: &impl RunHost) -> Option<&'static str> {
        self.preflight.as_ref()?.identity.run_set_moved_in(state)
    }

    /// Stop the pipeline in flight. Its worker stops at the next part, rule,
    /// section, stage boundary, deck or abort point, and its verdict is
    /// dropped. A design check it had finished is kept for
    /// [`Self::take_stopped_design_checks`]. Returns whether a pipeline was
    /// in flight.
    pub(crate) fn cancel_preflight(&mut self) -> bool {
        let Some(pending) = self.preflight.take() else {
            return false;
        };
        pending.cancel.store(true, Ordering::Relaxed);
        self.stopped_design_checks.push(pending.design_check);
        true
    }

    /// The design checks that stopped pipelines had finished, once each, for
    /// the session to publish while they still describe its design. A worker
    /// stopped before it finished its check sends none.
    pub(crate) fn take_stopped_design_checks(&mut self) -> Vec<WorkedOutDesignCheck> {
        let mut finished = Vec::new();
        self.stopped_design_checks
            .retain(|design_check| match design_check.try_recv() {
                Ok(Some(Ok(checked))) => {
                    finished.push(checked);
                    false
                }
                Ok(_) | Err(mpsc::TryRecvError::Disconnected) => false,
                Err(mpsc::TryRecvError::Empty) => true,
            });
        finished
    }

    /// The pipeline's verdict, once it has one. `None` while it runs or when
    /// none is in flight. A prepared run is retained here, when nothing has
    /// moved the retained run since the press.
    pub(crate) fn poll_preflight(&mut self, state: &impl RunHost) -> Option<PreflightOutcome> {
        let report = match self.preflight.as_ref()?.receiver.try_recv() {
            Ok(report) => Some(report),
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let pending = self.preflight.take()?;
        let current = pending.generation == self.retained_run_generation;
        let moved = pending.identity.run_set_moved_in(state);
        // Sent before the verdict, so it is here when the verdict is.
        let design_check = pending.design_check.try_recv().ok().flatten();
        let Some(WorkerReport { local, verdict }) = report else {
            // The worker ended without sending: a stage it was in failed.
            let verdict = match pending.stage.lock().map(|stage| *stage) {
                Ok(PreflightStage::EngineChecking(_)) => PreflightVerdict::NoVerdict,
                Ok(PreflightStage::Checking) => {
                    PreflightVerdict::NotPrepared(PreparationError::new(
                        PreparationStage::DesignChecks,
                        "Checking the design ended without a verdict",
                    ))
                }
                _ => PreflightVerdict::NotPrepared(PreparationError::new(
                    PreparationStage::Netlist,
                    "Preparing the run ended without a verdict",
                )),
            };
            return Some(PreflightOutcome {
                local: None,
                verdict,
                current,
                moved,
            });
        };
        let verdict = match verdict {
            WorkerVerdict::Blocked => PreflightVerdict::Blocked,
            WorkerVerdict::NotPrepared(error) => PreflightVerdict::NotPrepared(error),
            WorkerVerdict::Checked {
                snapshot,
                check,
                source_files,
            } => {
                let metadata = Box::new(snapshot.metadata());
                let retained = if current {
                    self.retain_prepared_run(
                        *snapshot,
                        RetainedRunInputs::Held {
                            identity: pending.identity,
                            source_files,
                        },
                    )
                } else {
                    Ok(())
                };
                match retained {
                    Ok(()) => PreflightVerdict::Checked {
                        metadata,
                        refusals: check.refusals,
                        converters: check.converters,
                    },
                    Err(error) => PreflightVerdict::NotPrepared(error),
                }
            }
        };
        Some(PreflightOutcome {
            local: local.map(|(report, model_files)| LocalChecks {
                report,
                model_files,
                design_check,
            }),
            verdict,
            current,
            moved,
        })
    }
}

/// The stage a test holds a pipeline's worker at.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldStage {
    /// Before it checks the design and collects what stops the run.
    Checking,
    /// Before it prepares the run.
    Preparing,
    /// Before the engine builds the decks.
    EngineChecking,
}

#[cfg(any(test, feature = "test-support"))]
impl HeldStage {
    const fn name(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Preparing => "preparing",
            Self::EngineChecking => "engine checking",
        }
    }
}

/// Test-only control of the pipeline's worker: hold it before a stage, and
/// record which thread ran each stage.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub(super) struct PreflightTestHooks {
    gate: Option<(HeldStage, mpsc::Receiver<()>)>,
    stages: Arc<Mutex<Vec<(&'static str, std::thread::ThreadId)>>>,
}

#[cfg(any(test, feature = "test-support"))]
pub(super) struct WorkerHooks {
    gate: std::cell::Cell<Option<(HeldStage, mpsc::Receiver<()>)>>,
    stages: Arc<Mutex<Vec<(&'static str, std::thread::ThreadId)>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl PreflightTestHooks {
    fn take_for_worker(&mut self) -> WorkerHooks {
        WorkerHooks {
            gate: std::cell::Cell::new(self.gate.take()),
            stages: Arc::clone(&self.stages),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl WorkerHooks {
    /// Record the stage beginning on this thread. The stage the test holds
    /// the worker at waits until the test releases it.
    fn enter(&self, stage: &'static str) {
        if let Ok(mut stages) = self.stages.lock() {
            stages.push((stage, std::thread::current().id()));
        }
        match self.gate.take() {
            Some((held, gate)) if held.name() == stage => {
                let _ = gate.recv();
            }
            other => self.gate.set(other),
        }
    }
}

/// The worker owns its hooks, so they drop when it ends, however it ends.
#[cfg(any(test, feature = "test-support"))]
impl Drop for WorkerHooks {
    fn drop(&mut self) {
        if let Ok(mut stages) = self.stages.lock() {
            stages.push(("finished", std::thread::current().id()));
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SimulationController {
    /// Hold the next pipeline's worker as it enters `stage`, until the
    /// returned sender sends or is dropped. A worker that ends before it
    /// reaches the stage is not held.
    pub fn hold_next_preflight_worker(&mut self, stage: HeldStage) -> mpsc::Sender<()> {
        let (release, gate) = mpsc::channel();
        self.preflight_test_hooks.gate = Some((stage, gate));
        release
    }

    /// Each stage the pipelines ran, with the thread it ran on.
    pub fn preflight_worker_stages(&self) -> Vec<(&'static str, std::thread::ThreadId)> {
        self.preflight_test_hooks
            .stages
            .lock()
            .map(|stages| stages.clone())
            .unwrap_or_default()
    }

    /// Start a pipeline on `state` and wait for its verdict, as the frames
    /// after a Preflight press do: the run it prepares is retained for
    /// dispatch. Returns what was prepared, or why it was not.
    pub fn preflight_run_set(
        &mut self,
        state: &impl RunHost,
    ) -> Result<PreparedRunMetadata, PreparationError> {
        const STEP: std::time::Duration = std::time::Duration::from_millis(1);
        self.start_preflight(state)?;
        let mut waited = std::time::Duration::ZERO;
        let outcome = loop {
            if let Some(outcome) = self.poll_preflight(state) {
                break outcome;
            }
            assert!(
                waited < std::time::Duration::from_secs(300),
                "the preflight pass did not finish"
            );
            std::thread::sleep(STEP);
            waited += STEP;
        };
        match outcome.verdict {
            PreflightVerdict::NotPrepared(error) => Err(error),
            PreflightVerdict::Checked { metadata, .. } if outcome.current => Ok(*metadata),
            PreflightVerdict::Checked { .. }
            | PreflightVerdict::Blocked
            | PreflightVerdict::NoVerdict => Err(PreparationError::new(
                PreparationStage::Netlist,
                "The check ended before the run was kept",
            )),
        }
    }
}
