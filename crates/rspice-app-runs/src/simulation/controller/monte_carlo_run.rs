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
//!
//! A run that keeps its trials for resume seals its campaign's identity
//! (seed, sampling, statistical parameters and the deck they vary) into its
//! facts. A later run of the same identity adopts every point an earlier
//! one kept whole as its own member rather than solve it again, and the
//! yield it stops on counts the adopted trials; any change to the identity
//! starts afresh.

use rspice_results::specification::{
    MonteCarloSpecificationGate, PreparedSpecification, SpecPointScope,
};
use rspice_results::specification_verdict::{SpecificationVerdict, SpecificationVerdictStatus};
use rspice_simulation::monte_carlo::auto_stop::TrialFold;
use rspice_simulation_contract::run_set::{MonteCarloSetup, RunMode};

use super::*;
use crate::simulation::execution::AuthorizedTaskDispatch;

/// What a Run press adopted from an earlier run of its campaign: the points,
/// by trial (`None` for the nominal point), whose kept analyses stand in for
/// their tasks.
#[derive(Debug, Default)]
pub(crate) struct Adopted {
    points: Vec<Option<u64>>,
}

impl Adopted {
    fn covers(&self, task: &AuthorizedTaskDispatch) -> bool {
        task.pvt_point()
            .is_some_and(|point| self.points.contains(&trial_of(Some(point))))
    }
}

/// The campaign `run` kept its trials for, where it kept them.
fn kept_campaign(
    run: &crate::state::SimulationRun,
) -> Option<&rspice_results::run_facts::MonteCarloCampaign> {
    run.facts.as_ref()?.monte_carlo.as_ref()
}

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
        task_pool::PendingTask::Stopped(turn) => turn.pvt_point.as_ref(),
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

    /// Before a Monte Carlo run that keeps its trials for resume starts:
    /// seal its campaign into the run's facts, and adopt into the run the
    /// points an earlier run of the same campaign kept whole, from the
    /// first of `tasks` on, up to the first it did not keep. An adopted
    /// result becomes the result of the new run's own task for it, so the
    /// run's record reads as if it had solved it. The run's log says where
    /// it resumes, or that it starts afresh because the campaign changed.
    pub(super) fn adopt_kept_trials<'t>(
        &mut self,
        state: &mut impl RunHost,
        run_id: u64,
        tasks: impl Iterator<Item = &'t AuthorizedTaskDispatch>,
    ) -> Adopted {
        let model = state.model();
        let setup = &model.sim_setup.run_set;
        if setup.mode != RunMode::MonteCarlo || !setup.monte_carlo.retain_trials {
            return Adopted::default();
        }
        let setup = &setup.monte_carlo;
        let retained = &model.simulation.retained;
        let Some(receipt) = retained
            .run_by_sequence(run_id)
            .and_then(|run| run.prepared_receipt())
        else {
            return Adopted::default();
        };
        let mut deck = receipt.source_content_digest().to_string();
        for source in receipt.project_model_sources() {
            deck.push(' ');
            deck.push_str(&source.content_digest().to_string());
        }
        // Older Run Set trials ignored .TOLERANCE even on a flat deck.
        // The same deck bytes are no longer the same sampling campaign.
        let mut tasks = tasks.peekable();
        let samples_parts = setup.variation.draws_mismatch()
            && tasks.peek().is_some_and(|task| {
                task.executable_netlist().lines().any(|line| {
                    line.split_whitespace()
                        .next()
                        .is_some_and(|word| word.eq_ignore_ascii_case(".tolerance"))
                })
            });
        if samples_parts {
            deck.push_str(" part-tolerances/v1");
        }
        let campaign = setup.campaign(deck);
        // The new run's points in the order it solves them, each with its
        // tasks in order.
        let mut wanted: Vec<(Option<u64>, Vec<&AuthorizedTaskDispatch>)> = Vec::new();
        for task in tasks {
            let Some(point) = task.pvt_point() else {
                continue;
            };
            let point = trial_of(Some(point));
            match wanted.iter_mut().find(|(at, _)| *at == point) {
                Some((_, tasks)) => tasks.push(task),
                None => wanted.push((point, vec![task])),
            }
        }
        // The history holds its newest run first.
        let earlier = || retained.runs.iter().filter(|run| run.id != run_id);
        let kept = earlier().find(|run| kept_campaign(run) == Some(&campaign));
        let changed = earlier()
            .find(|run| kept_campaign(run).is_some())
            .filter(|_| kept.is_none())
            .map(|run| run.id);
        let mut adopted = Adopted::default();
        let mut analyses = Vec::new();
        if let Some(kept) = kept {
            let mut by_point: std::collections::BTreeMap<Option<u64>, Vec<_>> = Default::default();
            for analysis in &kept.analyses {
                if let Some(point) = analysis.provenance().and_then(|p| p.pvt_point()) {
                    by_point
                        .entry(trial_of(Some(point)))
                        .or_default()
                        .push(analysis);
                }
            }
            // The run's results must stay in the order of its tasks, so only
            // a leading run of points is adopted.
            for (point, tasks) in &wanted {
                let Some(solved) = by_point.get(point).filter(|solved| {
                    solved.len() == tasks.len()
                        && solved
                            .iter()
                            .all(|analysis| analysis.error_message.is_none())
                }) else {
                    break;
                };
                let Some(own) = solved
                    .iter()
                    .zip(tasks)
                    .map(|(analysis, task)| self.as_result_of(analysis, task))
                    .collect::<Option<Vec<_>>>()
                else {
                    break;
                };
                adopted.points.push(*point);
                analyses.extend(own);
            }
        }
        let first = u64::from(setup.first_trial);
        let trials = setup.trials;
        let resumes_at = (first..first + u64::from(trials))
            .find(|trial| !adopted.points.contains(&Some(*trial)));
        let line = match (kept.map(|run| run.id), changed) {
            (Some(from), _) if adopted.points.iter().any(Option::is_some) => {
                let count = adopted.points.iter().flatten().count();
                Some(match resumes_at {
                    Some(at) => format!(
                        "Monte Carlo resumed at trial {at} of {trials}: the {count} trials Run \
                         {from} kept for this campaign are adopted, not solved again."
                    ),
                    None => format!(
                        "Monte Carlo solves no trial again: Run {from} kept all {trials} of this \
                         campaign's trials."
                    ),
                })
            }
            (None, Some(other)) if samples_parts => Some(format!(
                "Monte Carlo starts afresh. Run {other} used a different campaign. This run draws each part tolerance independently."
            )),
            (None, Some(other)) => Some(format!(
                "Monte Carlo starts afresh: Run {other} kept its trials for a different seed, \
                 sampling, parameter set or deck."
            )),
            _ => None,
        };
        let model = state.model_mut();
        if let Some(run) = model.simulation.retained.run_by_sequence_mut(run_id) {
            run.facts.get_or_insert_with(Default::default).monte_carlo = Some(campaign);
            for analysis in analyses {
                run.add_analysis(analysis);
            }
        }
        if let Some(line) = line {
            write_run_line(model, Some(run_id), LogSeverity::Info, line);
        }
        adopted
    }

    /// `analysis`, kept by an earlier run, as the result of `task` of the
    /// run now starting: the task's identity, plan revision and snapshot,
    /// at the task's point, its saved outputs the task's own. `None` where
    /// the kept analysis was solved at another point (a trial the run drew
    /// at a corner this run does not have), the task cannot be identified,
    /// or it asks for an output the kept analysis does not answer, which
    /// leaves it to be solved.
    fn as_result_of(
        &self,
        analysis: &crate::state::AnalysisResult,
        task: &AuthorizedTaskDispatch,
    ) -> Option<crate::state::AnalysisResult> {
        if analysis.provenance()?.pvt_point() != task.pvt_point() {
            return None;
        }
        let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
            self.current_source_domain,
            task.instance_id(),
            task.authored_instance_id(),
            task.source_revision(),
            task.snapshot_digest(),
            task.dependencies().to_vec(),
        )
        .and_then(|provenance| {
            provenance
                .with_pvt_point(task.pvt_point().cloned())
                .with_family_member(task.family_member().cloned())
        })
        .ok()?;
        // Each output the kept analysis evaluated is the task's output of
        // the same expression: the trials of another project name that
        // project's outputs, and this run's specifications read its own.
        let contracts = task.saved_output_contracts();
        if analysis.saved_output_receipts.len() != contracts.len() {
            return None;
        }
        let receipts = analysis
            .saved_output_receipts
            .iter()
            .map(|kept| {
                contracts
                    .iter()
                    .find(|contract| {
                        contract.name() == kept.name
                            && contract.source_expression() == kept.source_expression
                            && contract.kind() == kept.output_kind
                            && contract.complex_policy() == kept.complex_policy
                            && contract.save() == kept.save
                    })
                    .map(|contract| {
                        contract.receipt(kept.status.clone(), kept.source_bindings.clone())
                    })
            })
            .collect::<Option<Vec<_>>>()?;
        let mut own = analysis.clone();
        own.id = 0;
        own.saved_output_receipts = receipts;
        Some(own.with_provenance(provenance))
    }

    /// Once the run's tasks are queued: drop those of the points it
    /// adopted, and count the adopted trials toward the yield it stops on.
    pub(super) fn skip_adopted_trials(&mut self, state: &mut impl RunHost, adopted: Adopted) {
        if adopted.points.is_empty() {
            return;
        }
        let queued = self.pending_analyses.len();
        self.pending_analyses
            .retain(|task| !task.queued().is_some_and(|task| adopted.covers(task)));
        self.current_analysis_idx += queued - self.pending_analyses.len();
        let Some(mut active) = self.active_monte_carlo.take() else {
            return;
        };
        for trial in adopted.points.iter().flatten() {
            if active.ended {
                break;
            }
            self.fold_trial(state, &mut active, *trial);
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
        self.fold_trial(state, active, trial);
    }

    /// Judge `trial`, every analysis of which the run now holds, and stop
    /// the run once every yield is known.
    fn fold_trial(&mut self, state: &mut impl RunHost, active: &mut ActiveMonteCarlo, trial: u64) {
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
        let analyses = run
            .analyses
            .iter()
            .filter(|analysis| {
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
