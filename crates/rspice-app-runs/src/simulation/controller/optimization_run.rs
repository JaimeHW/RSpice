//! Run in Optimization mode: tune the test's Tunable variables toward the
//! goals set on its outputs.
//!
//! Each candidate is a run of the test at its nominal point (the run set's
//! rows and corners left out) with the candidate's numbers in place of the
//! tuned variables' values, on the design and the test as they stood when Run
//! was pressed: a worker prepares each from one copy taken then, so an edit
//! made while the search runs changes none of them. When a candidate's run
//! ends, each goal reads its output's value there, the goals' costs add up to
//! the candidate's, and the search names the next candidate from every one
//! scored so far. Only the
//! best candidate's run is kept; once the search ends, the history of every
//! candidate joins that run as its Optimization analysis, which Results
//! shows with the best point named and offers to write into the variables.

use rspice_results::saved_output::SavedOutputMaterializationStatus;
use rspice_results::waveform::RetainedWaveform;
use rspice_simulation::optimization::candidates::{
    CandidateMethod, CandidateSearch, CandidateVariable, NextCandidate, ScoredCandidate,
};
use rspice_simulation_contract::design_variable_quantity::read_number;
use rspice_simulation_contract::run_set::{OptimizationMethod, OptimizationSetup, RunMode};
use rspice_simulation_contract::run_setup::TestSetup;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use super::SimulationController;
use super::prepared_run::{FrozenRunPreparation, test_setup};
use crate::diagnostics::LogSeverity;
use crate::product::{DesignVariableId, SavedOutputId, SimulationPlanId};
use crate::simulation::RunHost;
use crate::simulation::execution::PreparedRunSnapshot;
use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisType, RetainedTrace, SimulationRun,
};
use rspice_app_state::state::SimulationCampaignMembership;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_simulation::execution::preparation::MachineMemory;
use rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt;

/// The optimization a Run press started, between its candidates' runs.
pub(crate) struct ActiveOptimization {
    /// What every candidate is prepared from; `None` while a worker has it.
    base: Option<Box<CandidateBase>>,
    /// The candidate a worker is preparing.
    preparing: Option<PreparingCandidate>,
    setup: OptimizationSetup,
    search: CandidateSearch,
    /// The variables tuned, in the search's order.
    variables: Vec<DesignVariableId>,
    /// Each goal's output name, in the setup's order.
    outputs: Vec<(SavedOutputId, String)>,
    scored: Vec<ScoredCandidate>,
    /// What each goal read at each scored candidate.
    readings: Vec<Vec<Option<f64>>>,
    /// The size each goal's misses are measured against, set by the start.
    scales: Option<Vec<f64>>,
    /// The candidate being prepared, or whose run is in flight.
    in_flight: Option<Vec<f64>>,
    /// The best scored candidate and the run that holds its results.
    best: Option<(usize, u64)>,
    stopped: bool,
    /// Its place among the enabled tests and the test's name, for the search
    /// of one of them: each candidate's run is that test's.
    member: Option<(SimulationCampaignMembership, String)>,
}

/// What every candidate of a search is prepared from: the session's model as
/// it stood at Run, with the test at its nominal point alone.
struct CandidateBase {
    model: Model,
    plan: SimulationPlanId,
    /// The test as it stood at Run, which each candidate's run keeps as its
    /// setup; the numbers a candidate gives the tuned variables are the
    /// run's own, among the values its variables came to.
    setup: Option<TestSetup>,
    compilation: Option<ProjectCompileReceipt>,
    machine_memory: Option<MachineMemory>,
}

/// A candidate a worker is preparing. Dropped, it tells the worker to stop.
struct PreparingCandidate {
    receiver: mpsc::Receiver<PreparedCandidate>,
    cancel: Arc<AtomicBool>,
}

impl Drop for PreparingCandidate {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What the worker hands back: the base it took, and the candidate's run or
/// why it cannot be one.
struct PreparedCandidate {
    base: Box<CandidateBase>,
    snapshot: Result<Box<PreparedRunSnapshot>, String>,
}

impl CandidateBase {
    fn of(
        model: &Model,
        plan: SimulationPlanId,
        compilation: Option<ProjectCompileReceipt>,
        machine_memory: Option<MachineMemory>,
    ) -> Self {
        let setup = test_setup(model, plan);
        let mut model = model.clone();
        let run_set = &mut model.sim_setup.run_set;
        run_set.dimensions.clear();
        run_set.corners.clear();
        run_set.mode = RunMode::SweepsAndCorners;
        Self {
            model,
            plan,
            setup,
            compilation,
            machine_memory,
        }
    }

    /// The run of the candidate that gives the variables `values`.
    fn prepare(
        &mut self,
        values: Vec<(DesignVariableId, String)>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Box<PreparedRunSnapshot>, String> {
        // A shared variable's candidate value is set in this copy of the
        // shared list: the test reads it there, and nothing kept changes.
        let model = &mut self.model;
        let mut own = Vec::with_capacity(values.len());
        for (id, value) in values {
            let shared = model
                .sim_setup
                .shared_variables
                .iter_mut()
                .find(|variable| variable.id == id);
            match shared {
                Some(variable) => variable.expression = value,
                None => own.push((id, value)),
            }
        }
        model
            .workspace
            .content
            .update_design_variable_expressions(self.plan, &own)
            .map_err(|error| error.to_string())?;
        FrozenRunPreparation::freeze_model(model, self.compilation.clone(), self.machine_memory)
            .and_then(|frozen| frozen.keeping(self.setup.clone()).prepare(cancel, &|_| {}))
            .map(|(snapshot, _)| Box::new(snapshot))
            .map_err(|error| error.to_string())
    }
}

/// Why a search whose first candidate has no cost cannot start, `reason` being
/// what left it without one. A failed run is not kept, so what its first
/// failed analysis said is given here.
fn no_start(run: Option<&SimulationRun>, reason: &str) -> String {
    let failure = run.filter(|run| !run.success).and_then(|run| {
        run.analyses
            .iter()
            .find_map(|analysis| analysis.error_message.as_deref())
    });
    failure.map_or_else(
        || format!("The first candidate has no cost: {reason}"),
        |failure| format!("The first run failed: {failure}"),
    )
}

/// The status of a search that ended before it settled, and the title of the
/// notice that says why.
const STOPPED: &str = "Optimization stopped";

/// The same for a search whose last step was taken before it settled.
const OUT_OF_STEPS: &str = "Optimization used every step";

/// How a search ended.
enum Ending {
    /// Every goal was met.
    Met,
    /// The search settled.
    Settled,
    /// Every step was taken before the search settled.
    OutOfSteps,
    /// Stop was pressed.
    Stopped,
    /// It could not go on, for the reason this sentence gives.
    Refused(String),
}

/// Why Run will not optimize the active test, asked in the order the run
/// asks it: what to change before it can.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotReady {
    /// The tunable variable of this name has no Min and Max.
    Unbounded(String),
    /// The tunable variable `name` cannot be searched as it stands: its
    /// value or a bound is not a number, or its bounds leave its value no
    /// room. `words` says which, as [`NotReady::words`] does.
    Variable {
        name: String,
        words: String,
    },
    NoGoals,
    /// A goal cannot be scored as it stands: it reads an output the test no
    /// longer has, or lacks its target or a weight above 0.
    Goal(String),
    NoTunable,
    /// The search refuses the setup for a reason none of the above names.
    Search(String),
}

impl NotReady {
    /// In a few words, as the run chip's line says it: `no goals set`.
    #[must_use]
    pub fn words(&self) -> String {
        match self {
            Self::Unbounded(name) => format!("no Min and Max on {name}"),
            Self::Variable { words, .. } | Self::Goal(words) | Self::Search(words) => words.clone(),
            Self::NoGoals => "no goals set".to_owned(),
            Self::NoTunable => "no tunable variables".to_owned(),
        }
    }
}

/// Why Run will not optimize the active test as it stands: nothing where it
/// will, and nothing where no test is open.
#[must_use]
pub fn not_ready(model: &Model) -> Option<NotReady> {
    let (plan, _) = model.active_plan_revision()?;
    let payload = model.workspace.content.plan_data(plan)?;
    Readied::of(model, plan, payload).err()
}

/// What an optimization of the active test searches and scores, read from
/// its setup.
struct Readied {
    search: CandidateSearch,
    /// The variables tuned, in the search's order.
    variables: Vec<DesignVariableId>,
    /// Each goal's output and its name, in the setup's order.
    outputs: Vec<(SavedOutputId, String)>,
}

impl Readied {
    /// The search and the goals of the test `plan`, whose data is
    /// `payload`, or why the run cannot make them.
    fn of(
        model: &Model,
        plan: SimulationPlanId,
        payload: &crate::state::SimulationPlanPayload,
    ) -> Result<Self, NotReady> {
        let setup = &model.sim_setup.run_set.optimization;
        // Each start is read as the run reads it, shared variables and all,
        // and a tunable shared variable is tuned as the value this test runs
        // with: each candidate sets it for this test's run alone.
        let effective = model.variables_of_test(plan);
        let resolved = effective.resolve();
        let tunable = || effective.iter().filter(|variable| variable.tunable);
        // A variable with no range is the first thing to change, as the
        // Variables page shows it: before its value is read.
        if let Some(variable) = tunable().find(|variable| variable.allowed_range.is_none()) {
            return Err(NotReady::Unbounded(variable.name.clone()));
        }
        let mut candidates = Vec::new();
        let mut variables = Vec::new();
        for (index, variable) in effective.iter().enumerate() {
            let Some(range) = variable.allowed_range.as_ref().filter(|_| variable.tunable) else {
                continue;
            };
            let name = variable.name.clone();
            let refused = |words: String| NotReady::Variable {
                name: name.clone(),
                words,
            };
            let start = resolved
                .value(index)
                .and_then(|value| value.as_ref().ok())
                .copied()
                .ok_or_else(|| refused(format!("the value of {name} is not a number")))?;
            let bound = |text: &str, which: &str| {
                read_number(text, variable.quantity)
                    .map_err(|_| refused(format!("the {which} of {name} is not a number")))
            };
            let (min, max) = (bound(&range.minimum, "Min")?, bound(&range.maximum, "Max")?);
            if min >= max {
                return Err(refused(format!("the Min of {name} is not below its Max")));
            }
            if !(min..=max).contains(&start) {
                return Err(refused(format!(
                    "the value of {name} is outside its Min and Max"
                )));
            }
            candidates.push(CandidateVariable {
                min,
                max,
                name,
                start,
            });
            variables.push(variable.id);
        }
        if setup.goals.is_empty() {
            return Err(NotReady::NoGoals);
        }
        let mut outputs = Vec::with_capacity(setup.goals.len());
        for goal in &setup.goals {
            let output = payload
                .saved_outputs
                .iter()
                .find(|output| output.id == goal.output)
                .ok_or_else(|| {
                    NotReady::Goal("a goal reads an output the test no longer has".to_owned())
                })?;
            if let Some(reason) = goal.refusal(&output.name) {
                return Err(NotReady::Goal(words_of(&reason)));
            }
            outputs.push((output.id, output.name.clone()));
        }
        if candidates.is_empty() {
            return Err(NotReady::NoTunable);
        }
        let method = match setup.method {
            OptimizationMethod::Local => CandidateMethod::Local,
            OptimizationMethod::Global => CandidateMethod::Global { seed: setup.seed },
        };
        let search = CandidateSearch::new(candidates, method, setup.steps as usize)
            .map_err(|reason| NotReady::Search(words_of(&reason)))?;
        Ok(Self {
            search,
            variables,
            outputs,
        })
    }
}

/// A sentence said as words after a colon: its first letter lowered and
/// its full stop dropped, as `Give the goal on gain a target.` reads in
/// `Optimization will not run: give the goal on gain a target.`
fn words_of(sentence: &str) -> String {
    let sentence = sentence.trim_end_matches('.');
    let mut letters = sentence.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(letters).collect()
    })
}

impl ActiveOptimization {
    /// The optimization the setup of `model`'s open test asks for, or, in a
    /// few words, what to change before it can run. Its candidates are
    /// prepared with the project's Verilog-A as `compilation` has it and the
    /// machine's memory as `machine_memory` read it.
    pub(super) fn resolve(
        model: &Model,
        compilation: Option<ProjectCompileReceipt>,
        machine_memory: Option<MachineMemory>,
    ) -> Result<Self, String> {
        let (plan, _) = model
            .active_plan_revision()
            .ok_or_else(|| "no test is open".to_owned())?;
        let payload = model
            .workspace
            .content
            .plan_data(plan)
            .ok_or_else(|| "the test holds no variables to tune".to_owned())?;
        let Readied {
            search,
            variables,
            outputs,
        } = Readied::of(model, plan, payload).map_err(|why| why.words())?;
        Ok(Self {
            base: Some(Box::new(CandidateBase::of(
                model,
                plan,
                compilation,
                machine_memory,
            ))),
            preparing: None,
            setup: model.sim_setup.run_set.optimization.clone(),
            search,
            variables,
            outputs,
            scored: Vec::new(),
            readings: Vec::new(),
            scales: None,
            in_flight: None,
            best: None,
            stopped: false,
            member: None,
        })
    }

    /// Score the candidate whose run `run` holds: each goal's reading and
    /// the candidate's cost, or why it has none.
    fn score(&mut self, run: Option<&SimulationRun>) -> (Vec<Option<f64>>, Result<f64, String>) {
        let readings: Vec<Result<f64, String>> = self
            .outputs
            .iter()
            .map(|(output, name)| match run {
                Some(run) if run.success => reading(run, *output, name),
                Some(_) => Err("its run failed".to_owned()),
                None => Err("its run is gone".to_owned()),
            })
            .collect();
        let values: Vec<Option<f64>> = readings.iter().map(|value| value.clone().ok()).collect();
        let numbers = match readings.into_iter().collect::<Result<Vec<f64>, String>>() {
            Ok(numbers) => numbers,
            Err(reason) => return (values, Err(reason)),
        };
        let scales = self.scales.get_or_insert_with(|| {
            self.setup
                .goals
                .iter()
                .zip(&numbers)
                .map(|(goal, start)| goal.scale(*start))
                .collect()
        });
        let cost = self
            .setup
            .goals
            .iter()
            .zip(&numbers)
            .zip(scales.iter())
            .map(|((goal, value), scale)| goal.cost(*value, *scale))
            .sum::<f64>();
        let cost = if cost.is_finite() {
            Ok(cost)
        } else {
            Err("the goals' cost is not a number".to_owned())
        };
        (values, cost)
    }

    /// The size each goal's misses are measured against; none before a
    /// candidate has a cost.
    fn scales(&self) -> &[f64] {
        self.scales.as_deref().unwrap_or_default()
    }

    /// The candidate being prepared or run, as the status line says it.
    fn candidate_words(&self) -> String {
        format!(
            "Optimization: candidate {} of {}",
            self.scored.len() + 1,
            self.setup.steps
        )
    }

    /// The best cost scored so far.
    fn best_cost(&self) -> Option<f64> {
        self.best
            .and_then(|(index, _)| self.scored[index].cost.as_ref().ok().copied())
    }

    /// Every scored candidate with a cost, as the Optimization analysis the
    /// best run keeps: its cost, each variable and each goal's reading, by
    /// candidate number; `None` where no candidate has a cost.
    fn history(&self, converged: bool) -> Option<AnalysisResult> {
        let (best_index, _) = self.best?;
        let kept: Vec<usize> = (0..self.scored.len())
            .filter(|&index| self.scored[index].cost.is_ok())
            .collect();
        let numbers: Vec<f64> = kept.iter().map(|&index| (index + 1) as f64).collect();
        let column = |value: &dyn Fn(usize) -> f64| -> Vec<f64> {
            kept.iter().map(|&index| value(index)).collect()
        };
        let best = &self.scored[best_index];
        let best_cost = *best.cost.as_ref().ok()?;
        let mut traces = vec![RetainedTrace::new(
            "OPT_COST",
            numbers.clone(),
            column(&|index| *self.scored[index].cost.as_ref().unwrap_or(&f64::NAN)),
            "#e8b04b",
        )];
        let mut best_variables = BTreeMap::new();
        for (position, variable) in self.search.variables().iter().enumerate() {
            traces.push(RetainedTrace::new(
                format!("OPT_{}", variable.name),
                numbers.clone(),
                column(&|index| self.scored[index].values[position]),
                "#5aa9e6",
            ));
            best_variables.insert(variable.name.clone(), best.values[position]);
        }
        // An output two goals ask of, a lower and an upper limit say, reads
        // one number a candidate and has one signal.
        for (position, (output, name)) in self.outputs.iter().enumerate() {
            if self.outputs[..position]
                .iter()
                .any(|(earlier, _)| earlier == output)
            {
                continue;
            }
            traces.push(RetainedTrace::new(
                format!(
                    "{}{name}",
                    rspice_results::optimization::history::GOAL_PREFIX
                ),
                numbers.clone(),
                column(&|index| self.readings[index][position].unwrap_or(f64::NAN)),
                "#7fc97f",
            ));
        }
        Some(
            AnalysisResult::new(0, AnalysisType::Optimization, "Optimization")
                .with_family_metadata(AnalysisResultFamilyMetadata::Optimization {
                    iterations: numbers,
                    best_cost,
                    best_variables,
                    best_objectives: Vec::new(),
                    best_constraints: Vec::new(),
                    converged,
                })
                .with_waveforms(traces),
        )
    }
}

/// What the output `output` (named `name`) read on the run: the number its
/// expression evaluated to on an analysis, or the one sample of its trace on
/// an operating point; or why it read no one number.
fn reading(run: &SimulationRun, output: SavedOutputId, name: &str) -> Result<f64, String> {
    let mut reason = None;
    for analysis in &run.analyses {
        for receipt in analysis
            .saved_output_receipts
            .iter()
            .filter(|receipt| receipt.output_id == output)
        {
            match &receipt.status {
                SavedOutputMaterializationStatus::Evaluated { value } => return Ok(value.value()),
                SavedOutputMaterializationStatus::Materialized {
                    waveform_name,
                    sample_count: 1,
                    ..
                } => {
                    let sample = analysis
                        .waveforms
                        .iter()
                        .map(AsRef::<RetainedWaveform>::as_ref)
                        .find(|waveform| waveform.name == *waveform_name)
                        .and_then(|waveform| waveform.y.sample(0))
                        .filter(|value| value.is_finite());
                    if let Some(value) = sample {
                        return Ok(value);
                    }
                }
                SavedOutputMaterializationStatus::Unavailable { reason: why } => {
                    reason.get_or_insert_with(|| format!("{name} cannot be measured: {why}"));
                }
                _ => {
                    reason.get_or_insert_with(|| {
                        format!(
                            "{name} is a waveform, not one number; a goal needs a measurement, \
                             for example {}",
                            rspice_results::saved_output::peak_of(&receipt.source_expression)
                        )
                    });
                }
            }
        }
    }
    Err(reason.unwrap_or_else(|| {
        format!("{name} cannot be measured: no analysis of the test produces it")
    }))
}

/// `value` as a variable's value is written: every digit the search found.
fn written(value: f64) -> String {
    format!("{value:e}")
}

impl SimulationController {
    /// Start the optimization the active test's setup asks for, or say what
    /// to change before it can.
    pub(super) fn start_optimization(&mut self, state: &mut impl RunHost) {
        // The checked run is the swept plan's; an optimization makes its own
        // runs, one candidate at a time.
        self.clear_prepared_run();
        state.runs_mut().preflight.invalidate();
        let resolved = ActiveOptimization::resolve(
            state.model(),
            state.veriloga_compilation().cloned(),
            super::machine_memory::machine_memory(),
        );
        match resolved {
            Ok(active) => self.start_search(state, active),
            // Run is greyed while the setup will not run, so this answers a
            // setup that changed between the press and the start.
            Err(reason) => {
                let message = format!("Optimization did not start: {reason}.");
                let model = state.model_mut();
                model.record(
                    LogSeverity::Error,
                    crate::diagnostics::LogSource::Run,
                    message.clone(),
                );
                model.simulation.execution.status = "Run blocked".to_owned();
                state.prompt_warning(message);
            }
        }
    }

    /// Start the search `active` at its first candidate.
    fn start_search(&mut self, state: &mut impl RunHost, active: ActiveOptimization) {
        let start = active.search.start();
        self.active_optimization = Some(active);
        self.prepare_candidate(state, start);
    }

    /// Start the search of one of the enabled tests, named `name`, whose
    /// place among them is `membership`. The next test starts when it ends.
    pub(super) fn start_optimization_member(
        &mut self,
        state: &mut impl RunHost,
        mut search: ActiveOptimization,
        membership: SimulationCampaignMembership,
        name: String,
    ) {
        search.member = Some((membership, name));
        self.start_search(state, search);
    }

    /// Have a worker prepare the run of the candidate `values`, which starts
    /// once it is prepared.
    fn prepare_candidate(&mut self, state: &mut impl RunHost, values: Vec<f64>) {
        let Some(active) = self.active_optimization.as_mut() else {
            return;
        };
        let Some(mut base) = active.base.take() else {
            return;
        };
        let updates = active
            .variables
            .iter()
            .zip(&values)
            .map(|(variable, value)| (*variable, written(*value)))
            .collect();
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        active.in_flight = Some(values);
        active.preparing = Some(PreparingCandidate {
            receiver,
            cancel: Arc::clone(&cancel),
        });
        state.model_mut().simulation.execution.status = active.candidate_words();
        super::spawn_or_inline(move || {
            // A constant function or a loop the preparation evaluates, and
            // the walks of the design's nets, end with the search too.
            rspice_core::engine::with_loop_abort(&cancel, || {
                rspice_design::interrupt::interruptible(&cancel, || {
                    let snapshot = base.prepare(updates, &cancel);
                    let _ = sender.send(PreparedCandidate { base, snapshot });
                });
            });
        });
    }

    /// Whether a worker is preparing the next candidate, so the optimization
    /// goes on though no run of it does.
    pub(super) fn is_preparing_candidate(&self) -> bool {
        self.active_optimization
            .as_ref()
            .is_some_and(|active| active.preparing.is_some())
    }

    /// Start the run of the candidate the worker has prepared, or end the
    /// search where it cannot start.
    pub(super) fn start_prepared_candidate(&mut self, state: &mut impl RunHost) {
        let Some(active) = self.active_optimization.as_mut() else {
            return;
        };
        let Some(preparing) = active.preparing.as_ref() else {
            return;
        };
        let snapshot = match preparing.receiver.try_recv() {
            Ok(PreparedCandidate { base, snapshot }) => {
                active.base = Some(base);
                snapshot
            }
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("its run could not be prepared".to_owned())
            }
        };
        active.preparing = None;
        let status = active.candidate_words();
        let member = active.member.clone();
        let started = snapshot
            .and_then(|snapshot| self.run_authorization.authorize_campaign_member(*snapshot))
            .and_then(|dispatch| {
                let member = member
                    .as_ref()
                    .map(|(membership, name)| (membership.clone(), name.as_str()));
                self.start_authorized_dispatch(state, dispatch, member, None, None)
                    .map_err(|error| error.to_string())
            });
        match started {
            Ok(()) => state.model_mut().simulation.execution.status = status,
            Err(reason) => {
                if let Some(active) = self.active_optimization.take() {
                    let number = active.scored.len() + 1;
                    self.finish_optimization(
                        state,
                        active,
                        Ending::Refused(format!("Candidate {number} could not start: {reason}")),
                    );
                }
            }
        }
    }

    /// End the search at the candidate the worker is preparing, which no run
    /// has started for.
    pub(super) fn stop_preparing_candidate(&mut self, state: &mut impl RunHost) {
        let execution = &mut state.model_mut().simulation.execution;
        execution.trigger_abort = false;
        execution.abort_request = None;
        self.stop_campaign();
        if let Some(active) = self.active_optimization.take() {
            self.finish_optimization(state, active, Ending::Stopped);
        }
    }

    /// Score the candidate whose run just ended, keep its run only while it
    /// is the best, and start the next candidate or end the search.
    pub(super) fn complete_optimization_candidate(
        &mut self,
        state: &mut impl RunHost,
        completed_run: Option<u64>,
    ) {
        let Some(mut active) = self.active_optimization.take() else {
            return;
        };
        let Some(values) = active.in_flight.take() else {
            self.active_optimization = Some(active);
            return;
        };
        if active.stopped {
            // A stopped candidate's run is partial: it scores nothing.
            if let Some(run) = completed_run {
                self.discard_run(state, run);
            }
            self.finish_optimization(state, active, Ending::Stopped);
            return;
        }
        let run =
            completed_run.and_then(|id| state.model().simulation.retained.run_by_sequence(id));
        let (readings, cost) = active.score(run);
        if active.scored.is_empty()
            && let Err(reason) = &cost
        {
            let reason = no_start(run, reason);
            if let Some(run) = completed_run {
                self.discard_run(state, run);
            }
            self.finish_optimization(state, active, Ending::Refused(reason));
            return;
        }
        let improves = match (&cost, active.best_cost()) {
            (Ok(cost), Some(best)) => *cost < best,
            (Ok(_), None) => true,
            (Err(_), _) => false,
        };
        let index = active.scored.len();
        let met = active.setup.every_goal_met(&readings, active.scales());
        active.scored.push(ScoredCandidate { values, cost });
        active.readings.push(readings);
        let superseded = match completed_run {
            Some(run) if improves => active.best.replace((index, run)).map(|(_, old)| old),
            other => other,
        };
        if let Some(run) = superseded {
            self.discard_run(state, run);
        }
        if met && active.setup.stop_when_met {
            self.finish_optimization(state, active, Ending::Met);
            return;
        }
        match active.search.next(&active.scored) {
            NextCandidate::Simulate(next) => {
                self.active_optimization = Some(active);
                self.prepare_candidate(state, next);
            }
            NextCandidate::Settled => self.finish_optimization(state, active, Ending::Settled),
            NextCandidate::OutOfSteps => {
                self.finish_optimization(state, active, Ending::OutOfSteps);
            }
            NextCandidate::Refused(reason) => {
                let reason = format!("The search cannot go on: {reason}");
                self.finish_optimization(state, active, Ending::Refused(reason));
            }
        }
    }

    /// End the search and say how, and go on with the enabled tests where it
    /// was one of them: a search that kept no run, or could not go on, is a
    /// test that failed.
    fn finish_optimization(
        &mut self,
        state: &mut impl RunHost,
        active: ActiveOptimization,
        ending: Ending,
    ) {
        let member = active.member.is_some();
        let best = active.best.map(|(_, run)| run);
        let succeeded = best.is_some() && !matches!(ending, Ending::Refused(_));
        Self::conclude_optimization(state, active, ending);
        if member {
            self.complete_campaign_member(state, succeeded, best);
        }
    }

    /// The best run keeps the history of every candidate and is shown, and
    /// the Console says how the search ended. A search that could not go on
    /// is a failure of the run asked for, so a notice says it too.
    fn conclude_optimization(state: &mut impl RunHost, active: ActiveOptimization, ending: Ending) {
        let count = active.scored.len();
        let best_readings = active.best.map(|(index, _)| &active.readings[index]);
        let (setup, scales) = (&active.setup, active.scales());
        let met = best_readings.is_some_and(|read| setup.every_goal_met(read, scales));
        let limits_met = best_readings.is_some_and(|read| setup.every_limit_met(read, scales));
        let converged = matches!(ending, Ending::Met | Ending::Settled);
        let history = active.history(converged);
        let model = state.model_mut();
        if let (Some((_, run_id)), Some(history)) = (active.best, history)
            && let Some(run) = model.simulation.retained.run_by_sequence_mut(run_id)
        {
            run.add_analysis(history);
            debug_assert_eq!(
                rspice_formats::project_results::ProjectSimulationRun::from(&*run).check(),
                Ok(()),
                "a project file holds the best candidate's run"
            );
            let shown = run.analyses.len().saturating_sub(1);
            if model.show_ended_run(run_id) {
                let _ = model.simulation.select_analysis(shown);
            }
        }
        let candidates = match count {
            1 => "1 candidate".to_owned(),
            count => format!("{count} candidates"),
        };
        let kept = if active.best.is_some() {
            if met {
                "; the best meets every goal"
            } else if limits_met {
                "; the best meets every goal that states a number"
            } else {
                "; the best is kept"
            }
        } else {
            ""
        };
        let (line, status) = match ending {
            Ending::Met => (
                format!("Optimization met every goal after {candidates}."),
                "Optimization: every goal met",
            ),
            Ending::Settled => (
                format!("Optimization settled after {candidates}{kept}."),
                "Optimization complete",
            ),
            Ending::OutOfSteps => {
                let steps = match count {
                    1 => "1 step".to_owned(),
                    count => format!("{count} steps"),
                };
                model.report_warning(
                    OUT_OF_STEPS,
                    format!("It had not settled after {steps}{kept}. Raise Steps to go on."),
                );
                model.simulation.execution.status = OUT_OF_STEPS.to_owned();
                return;
            }
            Ending::Stopped => (
                format!("Optimization stopped after {candidates}{kept}."),
                STOPPED,
            ),
            Ending::Refused(reason) => {
                let kept = match (active.best.is_some(), met) {
                    (false, _) => String::new(),
                    (true, false) => format!(" The best of {candidates} is kept."),
                    (true, true) => {
                        format!(" The best of {candidates} is kept, and it meets every goal.")
                    }
                };
                let reason = reason.trim_end_matches('.');
                model.report_failure(STOPPED, format!("{reason}.{kept}"));
                model.simulation.execution.status = STOPPED.to_owned();
                return;
            }
        };
        model.record(LogSeverity::Info, crate::diagnostics::LogSource::Run, line);
        model.simulation.execution.status = status.to_owned();
    }

    /// Stop the search at the candidate in flight; the best so far is kept.
    pub(super) fn stop_optimization(&mut self) {
        if let Some(active) = self.active_optimization.as_mut() {
            active.stopped = true;
        }
    }

    /// Drop the run `run` of a candidate that ended and is not the best.
    fn discard_run(&self, state: &mut impl RunHost, run: u64) {
        let simulation = &mut state.model_mut().simulation;
        // The store keeps every run while one executes. This one has ended,
        // but the running flag is copied from the runner only at the end of
        // the frame, so it is read from the runner now.
        simulation.execution.is_running = self.runner.is_running();
        simulation.discard_run(run);
    }
}

#[cfg(test)]
mod tests;
