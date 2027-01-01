//! The enabled tests, checked and prepared off the UI thread and started
//! together.
//!
//! The press copies the session's model once. One worker takes the tests in
//! the tests list's order, each through what Run does with one: it opens the
//! test in the copy, checks the design it runs, collects what stops it,
//! prepares its run and has the engine build its decks. So a later test never
//! reads an edit made while an earlier one runs, and a test that cannot start
//! says why before anything has started. A test set to Optimization is
//! checked the same way and then holds its search in place of a run.
//!
//! The frame loop takes the tests when the last of them is ready. They start
//! together, or wait behind the run in progress, as [`run_queue`] keeps them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use super::engine_check::{DesignCheckRun, LocalCheckRun};
use super::optimization_run::ActiveOptimization;
use super::prepared_run::{FrozenRunPreparation, activate_campaign_plan};
use super::{
    ActiveSimulationCampaign, MemberRun, PreparedCampaignMember, SimulationController,
    TestsDispatchReceipt,
};
use crate::diagnostics::LogSeverity;
use crate::product::SimulationPlanId;
use crate::simulation::RunHost;
use crate::simulation::execution::{EngineRefusal, PreparationError};
use crate::state::{CampaignMemberRefusal, PreflightIssue, PreflightRemediation};
use rspice_app_state::workbench::app_state::diagnostic_store::producers::RefusedMember;
use rspice_app_state::workbench::app_state::model::{Model, ModelFilesOnDisk, SlotFacts};
use rspice_simulation::execution::run_memory::MemoryWarning;
use rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt;
use rspice_simulation_contract::run_set::RunMode;

/// The checks Run makes of a test, which the worker makes of each of them
/// over its copy of the session's model.
#[derive(Clone, Copy)]
pub struct TestChecks {
    /// The design check and the collection of what stops the run.
    pub local: LocalCheckRun,
    /// Choose the analysis of a test nobody has edited, as Run does, and say
    /// which: `None` for a test someone has edited.
    pub choose_analysis: fn(&mut Model) -> Option<Result<String, String>>,
    /// What a refused preparation stands as.
    pub not_prepared: fn(&Model, &PreparationError) -> Vec<PreflightIssue>,
    /// What the engine's refusals of the prepared decks stand as.
    pub not_built: fn(&Model, &[EngineRefusal]) -> Vec<PreflightIssue>,
}

/// Why a test cannot start.
pub(crate) enum TestRefusal {
    /// What stops it, each with what to change.
    Issues(Vec<PreflightIssue>),
    /// Its preparation was refused, and what that stands as.
    NotPrepared(Box<PreparationError>, Vec<PreflightIssue>),
    /// It was not opened, or its mode will not run, in a few words.
    Words(String),
}

impl TestRefusal {
    /// Why the test cannot start, each cause a sentence, a limit the run
    /// would go past in the reader's words.
    fn words(&self, state: &impl RunHost) -> String {
        let issues = match self {
            Self::Words(words) => return words.clone(),
            Self::NotPrepared(error, issues) => {
                if let Some(limit) = error.catalogued_limit() {
                    return state.resource_refusal(limit);
                }
                if issues.is_empty() {
                    return error.to_string();
                }
                issues
            }
            Self::Issues(issues) => issues,
        };
        issues
            .iter()
            .map(|issue| format!("{}.", issue.observed.trim().trim_end_matches('.')))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Whether only design-rule errors stop the test. Each of them is a
    /// finding of its own, which one more for every test would repeat.
    fn is_the_designs(&self) -> bool {
        matches!(self, Self::Issues(issues) if issues
            .iter()
            .all(|issue| issue.remediation == PreflightRemediation::DesignRuleErrors))
    }
}

/// What a test's run needs of the machine.
#[derive(Clone, Copy)]
pub(crate) struct TestNeeds {
    /// The memory it needs, where that is more than is free.
    pub(crate) memory: Option<MemoryWarning>,
    /// The most it may write to the results drive.
    pub(crate) bytes: Option<u64>,
}

/// A test that can start.
pub(crate) struct ReadyTest {
    run: MemberRun,
    tasks: usize,
    needs: TestNeeds,
}

/// One of the tests, as the worker left it.
pub(crate) struct CheckedTest {
    pub(crate) test: SimulationPlanId,
    pub(crate) name: String,
    /// The analysis chosen for it, where nobody has edited it.
    pub(crate) choice: Option<String>,
    pub(crate) outcome: Result<ReadyTest, TestRefusal>,
}

/// What the worker looked at on the way to a test, for the session to hold:
/// the model files on disk, and the design check it ran.
pub(crate) type LookedAt = (ModelFilesOnDisk, DesignCheckRun);

/// Every test, once the last of them has been checked.
pub(crate) struct CheckedTests {
    pub(crate) looked_at: Vec<LookedAt>,
    /// In the order they run.
    pub(crate) tests: Vec<CheckedTest>,
}

enum Report {
    LookedAt(Box<LookedAt>),
    Test(Box<CheckedTest>),
}

/// The tests a worker is checking. Dropped, it tells the worker to stop.
pub(super) struct PendingTests {
    receiver: mpsc::Receiver<Report>,
    cancel: Arc<AtomicBool>,
    /// How many of them the worker has begun.
    begun: Arc<AtomicUsize>,
    asked: Vec<(SimulationPlanId, String)>,
    found: CheckedTests,
}

impl Drop for PendingTests {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What the worker checks the tests from.
struct Worker {
    model: Box<Model>,
    facts: SlotFacts,
    compilation: Option<ProjectCompileReceipt>,
    machine_memory: Option<rspice_simulation::execution::preparation::MachineMemory>,
    /// `None` for a test of the run tier, which starts what it prepared.
    checks: Option<TestChecks>,
    cancel: Arc<AtomicBool>,
    sender: mpsc::Sender<Report>,
}

impl Worker {
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Check the test `plan` and prepare it. `None` once told to stop.
    fn check(
        &mut self,
        plan: SimulationPlanId,
        choice: &mut Option<String>,
    ) -> Option<Result<ReadyTest, TestRefusal>> {
        if let Err(reason) = activate_campaign_plan(&mut self.model, plan) {
            return Some(Err(TestRefusal::Words(reason)));
        }
        if let Some(checks) = self.checks {
            match (checks.choose_analysis)(&mut self.model) {
                Some(Ok(chosen)) => *choice = Some(chosen),
                Some(Err(reason)) => return Some(Err(TestRefusal::Words(reason))),
                None => {}
            }
            let checked = (checks.local.check_design)(&mut self.model, self.facts);
            let looked_at = (self.model.model_files_on_disk.clone(), checked);
            let _ = self.sender.send(Report::LookedAt(Box::new(looked_at)));
            let report = (checks.local.collect)(&self.model, self.facts)?;
            if !report.blockers.is_empty() {
                return Some(Err(TestRefusal::Issues(report.blockers)));
            }
        }
        let prepared = FrozenRunPreparation::freeze_model(
            &self.model,
            self.compilation.clone(),
            self.machine_memory,
        )
        .and_then(|frozen| frozen.prepare(&self.cancel, &|_| {}));
        if self.stopped() {
            return None;
        }
        let snapshot = match prepared {
            Ok((snapshot, _)) => snapshot,
            Err(error) => {
                let issues = self
                    .checks
                    .map(|checks| (checks.not_prepared)(&self.model, &error))
                    .unwrap_or_default();
                return Some(Err(TestRefusal::NotPrepared(Box::new(error), issues)));
            }
        };
        if let Some(checks) = self.checks {
            let built = snapshot.engine_check_reporting(&self.cancel, &|_| {});
            if self.stopped() {
                return None;
            }
            let refused = (checks.not_built)(&self.model, &built.refusals);
            if !refused.is_empty() {
                return Some(Err(TestRefusal::Issues(refused)));
            }
        }
        let metadata = snapshot.metadata();
        let bytes = SimulationController::run_size_bound(&self.model);
        let run = if self.model.sim_setup.run_set.mode == RunMode::Optimization {
            let search = ActiveOptimization::resolve(
                &self.model,
                self.compilation.clone(),
                self.machine_memory,
            );
            match search {
                Ok(search) => MemberRun::Optimization(Box::new(search)),
                Err(words) => {
                    return Some(Err(TestRefusal::Words(format!(
                        "Optimization will not run: {words}"
                    ))));
                }
            }
        } else {
            MemberRun::Set(Box::new(snapshot))
        };
        Some(Ok(ReadyTest {
            run,
            tasks: metadata.task_count,
            needs: TestNeeds {
                memory: metadata.memory_warning,
                bytes,
            },
        }))
    }
}

impl SimulationController {
    /// Copy the session's model and start a worker that checks and prepares
    /// the tests `tests` from the copy, in that order. Tests being checked
    /// for an earlier press are dropped.
    pub(crate) fn start_checking_tests(
        &mut self,
        state: &impl RunHost,
        tests: &[SimulationPlanId],
        checks: Option<TestChecks>,
    ) {
        let setup = &state.model().sim_setup;
        let mut asked = Vec::<(SimulationPlanId, String)>::with_capacity(tests.len());
        for test in tests {
            if asked.iter().all(|(held, _)| held != test) {
                let name = setup.plan_name(*test).map_or_else(
                    || "A deleted test".to_owned(),
                    |name| name.as_str().to_owned(),
                );
                asked.push((*test, name));
            }
        }
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let begun = Arc::new(AtomicUsize::new(0));
        let mut worker = Worker {
            model: Box::new(state.model().clone()),
            facts: state.slot_facts(),
            compilation: state.veriloga_compilation().cloned(),
            machine_memory: super::machine_memory::machine_memory(),
            checks,
            cancel: Arc::clone(&cancel),
            sender,
        };
        self.checking_tests = Some(PendingTests {
            receiver,
            cancel: Arc::clone(&cancel),
            begun: Arc::clone(&begun),
            asked: asked.clone(),
            found: CheckedTests {
                looked_at: Vec::new(),
                tests: Vec::with_capacity(asked.len()),
            },
        });
        super::spawn_or_inline(move || {
            // Everything a test's checks and preparation evaluate or walk
            // polls the flag, so a Stop ends the test in hand too.
            rspice_core::engine::with_loop_abort(&cancel, || {
                rspice_design::interrupt::interruptible(&cancel, || {
                    for (test, name) in asked {
                        if worker.stopped() {
                            return;
                        }
                        begun.fetch_add(1, Ordering::Relaxed);
                        let mut choice = None;
                        let Some(outcome) = worker.check(test, &mut choice) else {
                            return;
                        };
                        let checked = CheckedTest {
                            test,
                            name,
                            choice,
                            outcome,
                        };
                        let _ = worker.sender.send(Report::Test(Box::new(checked)));
                    }
                });
            });
        });
    }

    /// The enabled test being checked and how many there are, while a worker
    /// checks them.
    pub fn checking_tests(&self) -> Option<(usize, usize)> {
        let pending = self.checking_tests.as_ref()?;
        let begun = pending.begun.load(Ordering::Relaxed);
        Some((begun.max(1), pending.asked.len()))
    }

    /// Drop the tests being checked and the ones held for the reader's
    /// answer: nothing of them has started. Whether there were any.
    pub fn drop_tests_before_they_run(&mut self) -> bool {
        self.checking_tests.take().is_some() | self.held_tests.take().is_some()
    }

    /// The tests, once the worker has ended. `None` while it checks them.
    /// One the worker never reported, because its check failed, is refused.
    pub(crate) fn take_checked_tests(&mut self) -> Option<CheckedTests> {
        let pending = self.checking_tests.as_mut()?;
        loop {
            match pending.receiver.try_recv() {
                Ok(Report::LookedAt(looked_at)) => pending.found.looked_at.push(*looked_at),
                Ok(Report::Test(test)) => pending.found.tests.push(*test),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        let mut pending = self.checking_tests.take()?;
        let mut found = CheckedTests {
            looked_at: std::mem::take(&mut pending.found.looked_at),
            tests: std::mem::take(&mut pending.found.tests),
        };
        let unsaid = pending.asked.iter().skip(found.tests.len());
        found.tests.extend(unsaid.map(|(test, name)| CheckedTest {
            test: *test,
            name: name.clone(),
            choice: None,
            outcome: Err(TestRefusal::Words(
                "its check ended without a verdict".to_owned(),
            )),
        }));
        Some(found)
    }

    /// Keep the checked tests `tests` until [`Self::start_held_tests`].
    pub(crate) fn hold_tests(&mut self, tests: Vec<CheckedTest>) {
        self.held_tests = Some(tests);
    }

    /// Each held test that can start, by name, and what its run needs.
    pub(crate) fn held_tests(&self) -> impl Iterator<Item = (&str, TestNeeds)> {
        self.held_tests.iter().flatten().filter_map(|test| {
            let ready = test.outcome.as_ref().ok()?;
            Some((test.name.as_str(), ready.needs))
        })
    }

    /// Start the held tests that can start, one after another, behind the
    /// run in progress where one goes. Each that cannot is skipped: the
    /// Console and the Problems page keep why. `None` when none is held.
    pub(crate) fn start_held_tests(
        &mut self,
        state: &mut impl RunHost,
    ) -> Option<TestsDispatchReceipt> {
        let tests = self.held_tests.take()?;
        let member_count = u32::try_from(tests.len()).unwrap_or(u32::MAX);
        let campaign_id = crate::product::SimulationCampaignId::new();
        let mut pending = VecDeque::with_capacity(tests.len());
        let mut skipped = Vec::new();
        let mut task_count = 0_usize;
        for (index, checked) in tests.into_iter().enumerate() {
            let member_index = u32::try_from(index + 1).unwrap_or(u32::MAX);
            match checked.outcome {
                Ok(ready) => {
                    task_count = task_count.saturating_add(ready.tasks);
                    pending.push_back(PreparedCampaignMember {
                        test: checked.test,
                        plan_name: checked.name,
                        member_index,
                        run: ready.run,
                    });
                }
                Err(refusal) => {
                    let why = refusal.words(state);
                    skipped.push((member_index, checked.test, checked.name, why, refusal));
                }
            }
        }
        let started = pending.len();
        let mut campaign = ActiveSimulationCampaign {
            id: campaign_id,
            member_count,
            completed_count: 0,
            failed_count: 0,
            skipped_count: 0,
            unmet: Vec::new(),
            cancelled: false,
            pending,
            started: crate::time_compat::Instant::now(),
        };
        state.model_mut().record(
            LogSeverity::Info,
            crate::diagnostics::LogSource::Run,
            format!("Running {member_count} enabled tests, {task_count} analyses"),
        );
        for (index, test, name, why, refusal) in &skipped {
            let line = state.model_mut().record(
                LogSeverity::Error,
                crate::diagnostics::LogSource::Run,
                format!("{name} was skipped: {why}"),
            );
            campaign.skipped_count = campaign.skipped_count.saturating_add(1);
            if let TestRefusal::NotPrepared(error, _) = refusal {
                state
                    .model_mut()
                    .keep_refused_veriloga(error.refused_modules());
            }
            if refusal.is_the_designs() {
                continue;
            }
            Self::report_refused_member(
                state,
                RefusedMember {
                    campaign: campaign_id,
                    index: *index,
                    test: *test,
                    name,
                },
                CampaignMemberRefusal::Preparation,
                why,
                line,
            );
        }
        if started == 0 {
            // Nothing waits for a turn: what became of the tests is said now.
            Self::conclude_campaign(state, campaign);
        } else if self.has_active_batch() || self.active_campaign.is_some() {
            self.queue_campaign(state.model_mut(), campaign, task_count);
        } else {
            self.design_execution_epoch = state.model().design_execution_epoch;
            self.active_campaign = Some(campaign);
            self.dispatch_next_campaign_member(state);
        }
        Some(TestsDispatchReceipt {
            campaign_id,
            started,
            skipped: skipped
                .into_iter()
                .map(|(_, _, name, why, _)| (name, why))
                .collect(),
            task_count,
        })
    }

    /// Prepare the tests `test_ids` and start them, waiting for the worker:
    /// what a press of Run enabled tests and the frames after it do, without
    /// the checks Run makes of a design.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prepare_and_start_tests(
        &mut self,
        state: &mut impl RunHost,
        test_ids: &[SimulationPlanId],
    ) -> Result<TestsDispatchReceipt, String> {
        self.start_checking_tests(state, test_ids, None);
        let started = std::time::Instant::now();
        let checked = loop {
            if let Some(checked) = self.take_checked_tests() {
                break checked;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(300),
                "the tests were not prepared"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        self.hold_tests(checked.tests);
        self.start_held_tests(state)
            .ok_or_else(|| "no test was held".to_owned())
    }
}
