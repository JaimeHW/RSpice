//! Run in Monte Carlo mode: stop once the yield is known.
//!
//! A Monte Carlo run is the test run at each of its trials, after its
//! nominal point where the run runs that first, and its preparation lays the
//! tasks out trial by trial. Where the run stops once its yield is known,
//! each trial is judged against the limits sealed into the run, by the judge
//! the sign-off uses, as soon as its last analysis has finished. The trials
//! are folded in trial order; once every limit's yield is known at the run's
//! confidence, the trials not yet started are not run, and the run's log
//! (which the Console shows) says why and after how many trials.

use rspice_results::specification::{
    MonteCarloSpecificationGate, PreparedSpecification, SpecPointScope,
};
use rspice_results::specification_verdict::{SpecificationVerdict, SpecificationVerdictStatus};
use rspice_simulation::monte_carlo::auto_stop::TrialFold;
use rspice_simulation_contract::run_set::{MonteCarloSetup, RunMode};

use super::*;

/// The Monte Carlo run a Run press started, where it stops once its yield
/// is known.
#[derive(Debug)]
pub(crate) struct ActiveMonteCarlo {
    setup: MonteCarloSetup,
    /// The limits the trials are judged against, and the yield they are
    /// known against: read from the run once it holds them.
    judged: Option<Judged>,
    fold: TrialFold,
    ended: bool,
}

#[derive(Debug)]
struct Judged {
    specifications: Vec<PreparedSpecification>,
    /// The pass fraction each yield is known against.
    target: f64,
}

impl ActiveMonteCarlo {
    /// The run `model`'s run set starts, where it is a Monte Carlo run that
    /// stops once its yield is known.
    pub(super) fn of(model: &Model) -> Option<Self> {
        let run_set = &model.sim_setup.run_set;
        (run_set.mode == RunMode::MonteCarlo && run_set.monte_carlo.stop_when_known).then(|| Self {
            setup: run_set.monte_carlo.clone(),
            judged: None,
            fold: TrialFold::default(),
            ended: false,
        })
    }
}

impl Judged {
    /// The limits sealed into `run` that a trial can answer, and the yield
    /// target its plan's Monte Carlo gate sets: every trial, where it sets
    /// none.
    fn of(run: &crate::state::SimulationRun) -> Option<Self> {
        let receipt = run.prepared_receipt()?;
        let specifications = receipt
            .specifications()
            .iter()
            .filter(|specification| {
                let entry = specification.entry();
                (entry.min.is_some() || entry.max.is_some())
                    && entry.scope != SpecPointScope::Nominal
            })
            .cloned()
            .collect();
        let target = match receipt.specification_policy().policy().monte_carlo {
            MonteCarloSpecificationGate::NotGated => 1.0,
            MonteCarloSpecificationGate::YieldAtLeast { percent } => percent / 100.0,
        };
        Some(Self {
            specifications,
            target,
        })
    }
}

/// The trial an analysis or task was run at, where it was one.
fn trial_of(point: Option<&rspice_results::provenance::AnalysisResultPvtPoint>) -> Option<u64> {
    Some(point?.trial()?.number)
}

/// The trial a task of the run solves, whether it waits for its turn or
/// started before it.
fn pending_trial(task: &task_pool::PendingTask) -> Option<u64> {
    trial_of(match task {
        task_pool::PendingTask::Queued(task) => task.pvt_point(),
        task_pool::PendingTask::Started(early) => early.turn.pvt_point.as_ref(),
    })
}

/// `value` as a percentage is written in a line: as few digits as it needs.
fn percent(value: f64) -> String {
    format!("{} %", (value * 1e4).round() / 1e4)
}

impl SimulationController {
    /// Note the Monte Carlo run a Run press is starting, where it stops once
    /// its yield is known.
    pub(super) fn begin_monte_carlo(&mut self, state: &impl RunHost) {
        self.active_monte_carlo = ActiveMonteCarlo::of(state.model());
    }

    /// After each analysis of a Monte Carlo run that stops once its yield is
    /// known: judge the trial it finished, where it was the trial's last, and
    /// stop the run once every yield is known.
    pub(super) fn stop_monte_carlo_once_known(&mut self, state: &mut impl RunHost) {
        let Some(mut active) = self.active_monte_carlo.take() else {
            return;
        };
        if !active.ended {
            self.judge_finished_trial(state, &mut active);
        }
        self.active_monte_carlo = Some(active);
    }

    fn judge_finished_trial(&mut self, state: &mut impl RunHost, active: &mut ActiveMonteCarlo) {
        let Some(run) = self
            .current_run_id
            .and_then(|run_id| state.model().simulation.retained.run_by_sequence(run_id))
        else {
            return;
        };
        if active.judged.is_none() {
            active.judged = Judged::of(run);
            if active
                .judged
                .as_ref()
                .is_some_and(|judged| judged.specifications.is_empty())
            {
                active.ended = true;
                let line = "Monte Carlo runs every trial: no specification limits a value the \
                            trials measure, so no yield can be known early.";
                self.run_line(state.model_mut(), LogSeverity::Info, line);
                return;
            }
        }
        let Some(judged) = active.judged.as_ref() else {
            return;
        };
        let Some(trial) = run
            .analyses
            .last()
            .and_then(|analysis| trial_of(analysis.provenance()?.pvt_point()))
        else {
            return;
        };
        if self
            .pending_analyses
            .iter()
            .any(|task| pending_trial(task) == Some(trial))
        {
            return;
        }
        // The run lays its trials out one after another, so the finished
        // trial's analyses are the last the run kept.
        let analyses = run
            .analyses
            .iter()
            .rev()
            .take_while(|analysis| {
                trial_of(
                    analysis
                        .provenance()
                        .and_then(|provenance| provenance.pvt_point()),
                ) == Some(trial)
            })
            .map(|analysis| &analysis.data)
            .collect::<Vec<_>>();
        let verdicts = SpecificationVerdict::evaluate(&judged.specifications, analyses)
            .iter()
            .map(|verdict| match verdict.status() {
                SpecificationVerdictStatus::Pass => Some(true),
                SpecificationVerdictStatus::BoundFailure
                | SpecificationVerdictStatus::MeasurementFailure => Some(false),
                SpecificationVerdictStatus::MissingEvidence => None,
            })
            .collect();
        let Some(position) = trial
            .checked_sub(u64::from(active.setup.first_trial))
            .and_then(|position| usize::try_from(position).ok())
        else {
            return;
        };
        let confidence = active.setup.confidence_pct;
        let stop = active
            .fold
            .finish(position, verdicts, judged.target, confidence);
        let trials = active.setup.trials;
        let target = percent(judged.target * 100.0);
        if let Some(after) = stop {
            active.ended = true;
            self.clear_pending_tasks();
            self.run_line(
                state.model_mut(),
                LogSeverity::Info,
                format!(
                    "Monte Carlo stopped after {after} of {trials} trials: at {} confidence, \
                     every specification's yield is known to lie above or below {target}.",
                    percent(confidence),
                ),
            );
        } else if self.pending_analyses.is_empty() {
            active.ended = true;
            let unknown = active.fold.counts().unknown(judged.target, confidence);
            self.run_line(
                state.model_mut(),
                LogSeverity::Info,
                format!(
                    "Monte Carlo ran all {trials} trials: at {} confidence, {unknown} {} \
                     still not known to lie above or below {target}.",
                    percent(confidence),
                    if unknown == 1 {
                        "specification's yield is"
                    } else {
                        "specifications' yields are"
                    },
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests;
