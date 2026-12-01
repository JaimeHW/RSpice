//! Run in Optimization mode: tune the test's Tunable variables toward the
//! goals set on its outputs.
//!
//! Each candidate is a run of the test at its nominal point (the run set's
//! rows and corners left out) with the candidate's numbers in place of the
//! tuned variables' values. When a candidate's run ends, each goal reads its
//! output's value there, the goals' costs add up to the candidate's, and the
//! search names the next candidate from every one scored so far. Only the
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
use std::collections::BTreeMap;

use super::{SimulationController, SimulationRunIntent};
use crate::diagnostics::LogSeverity;
use crate::product::{DesignVariableId, ObjectRevision, SavedOutputId, SimulationPlanId};
use crate::simulation::RunHost;
use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisType, RetainedTrace, SimulationRun,
};
use rspice_app_state::workbench::app_state::model::Model;

/// The optimization a Run press started, between its candidates' runs.
#[derive(Debug)]
pub(crate) struct ActiveOptimization {
    plan: SimulationPlanId,
    /// The test as it stood at Run; an edit to it ends the search.
    revision: ObjectRevision,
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
    /// The candidate whose run is in flight.
    in_flight: Option<Vec<f64>>,
    /// The best scored candidate and the run that holds its results.
    best: Option<(usize, u64)>,
    stopped: bool,
}

/// How a search ended.
enum Ending {
    /// Every goal stated against a number was met.
    Met,
    /// The search settled, or took every step.
    Settled,
    /// Stop was pressed.
    Stopped,
    /// It could not go on.
    Refused(String),
}

impl ActiveOptimization {
    /// The optimization the active test's setup asks for, or what to change
    /// before it can run.
    fn resolve(model: &Model) -> Result<Self, String> {
        let (plan, revision) = model
            .active_plan_revision()
            .ok_or_else(|| "Open a test to optimize.".to_owned())?;
        let payload = model
            .workspace
            .content
            .plan_data(plan)
            .ok_or_else(|| "The test holds no variables to tune.".to_owned())?;
        let setup = model.sim_setup.run_set.optimization.clone();
        // Each start is read as the run reads it, shared variables and all,
        // and a tunable shared variable is tuned as the value this test runs
        // with: each candidate sets it for this test's run alone.
        let effective = model.variables_of_test(plan);
        let resolved = effective.resolve();
        let mut candidates = Vec::new();
        let mut variables = Vec::new();
        for (index, variable) in effective.iter().enumerate() {
            if !variable.tunable {
                continue;
            }
            let name = variable.name.clone();
            let start = resolved
                .value(index)
                .and_then(|value| value.as_ref().ok())
                .copied()
                .ok_or_else(|| format!("{name}: its value does not resolve to a number."))?;
            let range = variable
                .allowed_range
                .as_ref()
                .ok_or_else(|| format!("{name}: give it a Min and a Max on the Variables page."))?;
            let bound = |text: &str, which: &str| {
                read_number(text, variable.quantity)
                    .map_err(|_| format!("{name}: its {which} must be a number."))
            };
            candidates.push(CandidateVariable {
                min: bound(&range.minimum, "Min")?,
                max: bound(&range.maximum, "Max")?,
                name,
                start,
            });
            variables.push(variable.id);
        }
        if setup.goals.is_empty() {
            return Err("Add a goal on one of the test's outputs.".to_owned());
        }
        let mut outputs = Vec::with_capacity(setup.goals.len());
        for goal in &setup.goals {
            let output = payload
                .saved_outputs
                .iter()
                .find(|output| output.id == goal.output)
                .ok_or_else(|| {
                    "A goal reads an output the test no longer has; pick another.".to_owned()
                })?;
            if let Some(reason) = goal.refusal(&output.name) {
                return Err(reason);
            }
            outputs.push((output.id, output.name.clone()));
        }
        let method = match setup.method {
            OptimizationMethod::Local => CandidateMethod::Local,
            OptimizationMethod::Global => CandidateMethod::Global,
        };
        let search = CandidateSearch::new(candidates, method, setup.steps as usize)?;
        Ok(Self {
            plan,
            revision,
            setup,
            search,
            variables,
            outputs,
            scored: Vec::new(),
            readings: Vec::new(),
            scales: None,
            in_flight: None,
            best: None,
            stopped: false,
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
                Some(_) => Err("the candidate's run failed".to_owned()),
                None => Err("the candidate's run is gone".to_owned()),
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
        for (position, (_, name)) in self.outputs.iter().enumerate() {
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
                        format!("{name} is a waveform, not one number; a goal needs a measurement")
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
        match ActiveOptimization::resolve(state.model()) {
            Ok(active) => {
                let start = active.search.start();
                self.active_optimization = Some(active);
                self.start_candidate(state, start);
            }
            Err(reason) => {
                let model = state.model_mut();
                model.record(
                    LogSeverity::Error,
                    crate::diagnostics::LogSource::Run,
                    format!("Optimization did not start: {reason}"),
                );
                model.simulation.execution.status = "Run blocked".to_owned();
                state.prompt(reason);
            }
        }
    }

    /// Start the run of the candidate `values`, or end the search where it
    /// cannot start.
    fn start_candidate(&mut self, state: &mut impl RunHost, values: Vec<f64>) {
        let Some(mut active) = self.active_optimization.take() else {
            return;
        };
        if state.model().active_plan_revision() != Some((active.plan, active.revision)) {
            self.finish_optimization(
                state,
                active,
                Ending::Refused("the test changed while it was being optimized".to_owned()),
            );
            return;
        }
        let updates: Vec<(DesignVariableId, String)> = active
            .variables
            .iter()
            .zip(&values)
            .map(|(variable, value)| (*variable, written(*value)))
            .collect();
        let mut frozen = state.freeze();
        let prepared = (|| {
            let model = frozen.model_mut();
            // A shared variable's candidate value is set in this run's copy
            // of the shared list: the test reads it there, and nothing kept
            // changes.
            let (shared, own): (Vec<_>, Vec<_>) = updates.into_iter().partition(|(id, _)| {
                model
                    .sim_setup
                    .shared_variables
                    .iter()
                    .any(|variable| variable.id == *id)
            });
            for (id, value) in shared {
                if let Some(variable) = model
                    .sim_setup
                    .shared_variables
                    .iter_mut()
                    .find(|variable| variable.id == id)
                {
                    variable.expression = value;
                }
            }
            model
                .workspace
                .content
                .update_design_variable_expressions(active.plan, &own)
                .map_err(|error| error.to_string())?;
            let run_set = &mut model.sim_setup.run_set;
            run_set.dimensions.clear();
            run_set.corners.clear();
            run_set.mode = RunMode::SweepsAndCorners;
            Self::build_prepared_snapshot(&frozen, SimulationRunIntent::SimulateRunSet)
                .map_err(|error| error.to_string())
        })();
        let started = prepared
            .and_then(|snapshot| self.run_authorization.authorize_campaign_member(snapshot))
            .and_then(|dispatch| {
                self.start_authorized_dispatch(state, dispatch, None, None, None)
                    .map_err(|error| error.to_string())
            });
        if let Err(reason) = started {
            let number = active.scored.len() + 1;
            self.finish_optimization(
                state,
                active,
                Ending::Refused(format!("candidate {number} could not start: {reason}")),
            );
            return;
        }
        state.model_mut().simulation.execution.status = format!(
            "Optimization: candidate {} of {}",
            active.scored.len() + 1,
            active.setup.steps
        );
        active.in_flight = Some(values);
        self.active_optimization = Some(active);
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
            let reason = reason.clone();
            if let Some(run) = completed_run {
                self.discard_run(state, run);
            }
            self.finish_optimization(
                state,
                active,
                Ending::Refused(format!("the start has no cost: {reason}")),
            );
            return;
        }
        let improves = match (&cost, active.best_cost()) {
            (Ok(cost), Some(best)) => *cost < best,
            (Ok(_), None) => true,
            (Err(_), _) => false,
        };
        let index = active.scored.len();
        let met = active.setup.every_goal_met(&readings);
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
                self.start_candidate(state, next);
            }
            NextCandidate::Settled => self.finish_optimization(state, active, Ending::Settled),
            NextCandidate::Refused(reason) => {
                self.finish_optimization(state, active, Ending::Refused(reason));
            }
        }
    }

    /// End the search: the best run keeps the history of every candidate
    /// and is shown, and the Console says how it ended.
    fn finish_optimization(
        &mut self,
        state: &mut impl RunHost,
        active: ActiveOptimization,
        ending: Ending,
    ) {
        let count = active.scored.len();
        let met = active
            .best
            .is_some_and(|(index, _)| active.setup.every_goal_met(&active.readings[index]));
        let converged = matches!(ending, Ending::Met | Ending::Settled);
        let history = active.history(converged);
        let model = state.model_mut();
        if let (Some((_, run_id)), Some(history)) = (active.best, history)
            && let Some(run) = model.simulation.retained.run_by_sequence_mut(run_id)
        {
            run.add_analysis(history);
            let shown = run.analyses.len().saturating_sub(1);
            if model.simulation.select_run_by_sequence(run_id) {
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
            } else {
                "; the best is kept"
            }
        } else {
            ""
        };
        let (severity, line, status) = match &ending {
            Ending::Met => (
                LogSeverity::Info,
                format!("Optimization met every goal after {candidates}."),
                "Optimization: every goal met".to_owned(),
            ),
            Ending::Settled => (
                LogSeverity::Info,
                format!("Optimization settled after {candidates}{kept}."),
                "Optimization complete".to_owned(),
            ),
            Ending::Stopped => (
                LogSeverity::Info,
                format!("Optimization stopped after {candidates}{kept}."),
                "Optimization stopped".to_owned(),
            ),
            Ending::Refused(reason) => (
                LogSeverity::Error,
                format!("Optimization stopped after {candidates}: {reason}{kept}."),
                "Optimization stopped".to_owned(),
            ),
        };
        model.record(severity, crate::diagnostics::LogSource::Run, line);
        model.simulation.execution.status = status;
    }

    /// Stop the search at the candidate in flight; the best so far is kept.
    pub(super) fn stop_optimization(&mut self) {
        if let Some(active) = self.active_optimization.as_mut() {
            active.stopped = true;
        }
    }

    /// Delete the run `run` of a candidate that ended and is not the best.
    fn discard_run(&self, state: &mut impl RunHost, run: u64) {
        let simulation = &mut state.model_mut().simulation;
        // The store keeps every run while one executes. This one has ended,
        // but the running flag is copied from the runner only at the end of
        // the frame, so it is read from the runner now.
        simulation.execution.is_running = self.runner.is_running();
        simulation.delete_runs(|held| held.id != run);
    }
}

#[cfg(test)]
mod tests;
