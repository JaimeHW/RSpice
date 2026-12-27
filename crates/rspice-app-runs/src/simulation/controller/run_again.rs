//! Some tasks of an ended run, run again without editing its test.
//!
//! The tasks are prepared from the design and the test as they stand now, and
//! only they run: no point is switched, no corner ticked, and the test is left
//! at the revision it stands at. Where what was prepared is what the run ran,
//! the digest of its snapshot the one the run's record holds, the new results
//! take the place of the old ones in that run, and the run keeps which tasks
//! ran again and when. Otherwise they make a run of their own, named after
//! the one they came from. A run stopped while its tasks run again in it is
//! put back as it was.

use super::prepared_run::activate_campaign_plan;
use super::*;
use crate::simulation::execution::{AuthorizedRunDispatch, PreparationError, PreparationStage};
use crate::state::RunAgainRequest;

/// Some of an ended run's tasks, prepared to run again.
pub(super) struct RunAgain {
    /// The ended run, by number.
    source: u64,
    /// Its name as they were asked for.
    source_name: String,
    /// What the tasks are, as the reader asked for them.
    words: String,
    /// What a run of them alone is named by: the one point's corner, or
    /// the words.
    what: String,
    /// Whether the run's design and test stand as it ran them, so the tasks
    /// fill that run rather than making one of their own.
    into_source: bool,
}

impl RunAgain {
    /// What a run of the tasks alone is: `Rerun of Run 12: 3 failed points`.
    pub(super) fn title(&self) -> String {
        format!("Rerun of Run {}: {}", self.source, self.what)
    }

    /// The name of the run of the tasks alone numbered `number`, which
    /// keeps its number beside what it is: `Run 13 · Rerun of Run 12: 3
    /// failed points`.
    pub(super) fn name(&self, number: u64) -> String {
        format!("Run {number} \u{b7} {}", self.title())
    }
}

/// A run whose tasks run again in it, as it was before they began: what
/// Stop puts back.
pub(super) struct Filling {
    before: Box<crate::state::SimulationRun>,
    tasks: Vec<crate::product::AnalysisInstanceId>,
    /// When they began, in seconds since the Unix epoch.
    started: f64,
}

fn refused(error: impl Into<String>) -> PreparationError {
    PreparationError::new(PreparationStage::Authorization, error)
}

impl SimulationController {
    /// Start the tasks the reader asked to run again, or say why they cannot.
    pub(super) fn run_again_asked(&mut self, state: &mut impl RunHost) {
        let Some(request) = state.model_mut().simulation.execution.run_again.take() else {
            return;
        };
        // The menu greys what it knows before the press; a refusal found
        // while preparing is a notice, since nothing ran.
        if let Err(reason) = self.run_again(state, request) {
            state.model_mut().report_failure("Not run again", reason);
        }
    }

    /// Prepare `request`'s tasks from the design and the test as they stand,
    /// and start them, or put them behind the running run.
    pub fn run_again(
        &mut self,
        state: &mut impl RunHost,
        request: RunAgainRequest,
    ) -> Result<(), String> {
        let source = state
            .model()
            .simulation
            .retained
            .run_by_stable_id(request.run)
            .ok_or_else(|| {
                "That run is no longer kept, so none of its tasks can run again.".to_owned()
            })?;
        let source_name = source.name().to_owned();
        if !source.lifecycle.is_terminal() {
            return Err(format!(
                "{source_name} has not ended, so none of its tasks can run again yet."
            ));
        }
        let receipt = source.prepared_receipt().ok_or_else(|| {
            format!(
                "{source_name} does not record what it ran, so none of its tasks can run again."
            )
        })?;
        let Some(test) = receipt.simulation_plan_id() else {
            return Err(format!(
                "{source_name} ran a deck, whose tasks cannot run again alone: run the deck again."
            ));
        };
        if request.tasks.is_empty() {
            return Err(format!("No task of {source_name} was named to run again."));
        }
        let ran = receipt.prepared_snapshot_digest();
        let source_sequence = source.id;

        state.sync_active_schematic_to_workspace();
        let mut frozen = state.freeze();
        let prepared = activate_campaign_plan(frozen.model_mut(), test).and_then(|_| {
            if frozen.model_mut().sim_setup.run_set.mode
                == rspice_simulation_contract::run_set::RunMode::Optimization
            {
                return Err("an optimization chooses its own points".to_owned());
            }
            Self::build_prepared_snapshot(&frozen, SimulationRunIntent::SimulateRunSet)
                .map_err(|error| error.to_string())
        });
        drop(frozen);
        let snapshot =
            prepared.map_err(|error| format!("{source_name}'s tasks cannot run again: {error}"))?;
        let into_source = snapshot.digest() == ran;
        let mut dispatch = self
            .run_authorization
            .authorize_campaign_member(snapshot)
            .map_err(|error| format!("{source_name}'s tasks cannot run again: {error}"))?;
        dispatch.keep_tasks(&request.tasks).map_err(|_| {
            format!(
                "The test no longer holds every task of {source_name} that was asked for: run the test."
            )
        })?;
        let again = RunAgain {
            source: source_sequence,
            source_name,
            what: request
                .point
                .filter(|point| !point.trim().is_empty())
                .unwrap_or_else(|| request.words.clone()),
            words: request.words,
            into_source,
        };
        if self.has_active_batch() || self.active_campaign.is_some() {
            self.queue_run_again(state, dispatch, again);
            return Ok(());
        }
        self.design_execution_epoch = state.model().design_execution_epoch;
        self.start_authorized_dispatch(state, dispatch, None, None, Some(again))
            .map_err(|error| format!("The tasks could not start: {error}"))
    }

    /// Put `again`'s tasks behind the running run.
    fn queue_run_again(
        &mut self,
        state: &mut impl RunHost,
        dispatch: AuthorizedRunDispatch,
        again: RunAgain,
    ) {
        let name = again.title();
        let ticket = self.take_queue_ticket();
        state.model_mut().record(
            LogSeverity::Info,
            crate::diagnostics::LogSource::Run,
            format!("{name} waits for the running run to end, then runs"),
        );
        self.run_queue.push_back(run_queue::QueuedWork::Run {
            ticket,
            name,
            dispatch,
            prepared_deck: None,
            again: Some(again),
        });
        self.publish_pool(state.model_mut());
    }

    /// Open the ended run `again` names for `dispatch`'s tasks to run again
    /// in it, keeping it as it was for Stop to put back. `None` when the
    /// tasks make a run of their own.
    pub(super) fn open_to_run_again(
        &mut self,
        model: &mut Model,
        again: Option<&RunAgain>,
        dispatch: &AuthorizedRunDispatch,
    ) -> Result<Option<u64>, PreparationError> {
        let Some(again) = again.filter(|again| again.into_source) else {
            return Ok(None);
        };
        // The run kept as it was holds the times of every task that ended.
        let started = self.started_tasks();
        self.keep_task_times(model, &started);
        let run = model
            .simulation
            .retained
            .run_by_sequence_mut(again.source)
            .ok_or_else(|| refused(format!("{} is no longer kept", again.source_name)))?;
        let before = Box::new(run.clone());
        let tasks = dispatch
            .tasks()
            .map(crate::simulation::execution::AuthorizedTaskDispatch::instance_id)
            .collect::<Vec<_>>();
        run.reopen_to_run_again(tasks.clone()).map_err(refused)?;
        self.filling = Some(Filling {
            before,
            tasks,
            started: crate::time_compat::unix_epoch().as_secs_f64(),
        });
        Ok(Some(again.source))
    }

    /// Say in the run's log what runs again in it, and in the session's.
    pub(super) fn announce_run_again(
        state: &mut impl RunHost,
        run_sequence: u64,
        again: &RunAgain,
        filled: bool,
    ) {
        let line = if filled {
            format!("Running {} again", again.words)
        } else {
            format!("Running {} of {} again", again.words, again.source_name)
        };
        write_run_line(
            state.model_mut(),
            Some(run_sequence),
            LogSeverity::Info,
            &line,
        );
        if filled {
            state.model_mut().record_anchored(
                LogSeverity::Info,
                crate::diagnostics::LogSource::Run,
                format!("{}: {line}", again.source_name),
                crate::diagnostics::LogAnchor::ResultRun { run_sequence },
            );
            if let Some(run) = state
                .model()
                .simulation
                .retained
                .run_by_sequence(run_sequence)
            {
                let run_id = run.run_id;
                state.runs_mut().run_watch.run_started(run_id);
            }
        }
    }

    /// Settle the run its tasks ran again in: it succeeded when every task
    /// has a result and every result succeeded, and it keeps which tasks ran
    /// again and when. True when they were `stopped`, which puts the run
    /// back as it was, whatever finished before the stop took.
    pub(super) fn finish_filling(
        &mut self,
        model: &mut Model,
        run_sequence: Option<u64>,
        stopped: bool,
    ) -> bool {
        let run = run_sequence.and_then(|run| model.simulation.retained.run_by_sequence(run));
        if self.filling.is_some()
            && (stopped
                || run.is_some_and(|run| run.lifecycle == SimulationRunLifecycle::Cancelling))
        {
            return self.put_filled_run_back(model);
        }
        let Some(filling) = self.filling.take() else {
            return false;
        };
        let Some(run) =
            run_sequence.and_then(|run| model.simulation.retained.run_by_sequence_mut(run))
        else {
            return false;
        };
        let planned = run
            .prepared_receipt()
            .map_or(run.analyses.len(), |receipt| receipt.tasks().len());
        let success =
            run.analyses.len() == planned && run.analyses.iter().all(|analysis| analysis.success);
        let flipped = run.success != success;
        run.success = success;
        run.reruns.push(rspice_results::run::RunRerun {
            started: filling.started,
            ended: crate::time_compat::unix_epoch().as_secs_f64(),
            tasks: filling.tasks,
        });
        // What reads the run's verdict reads it again.
        if flipped {
            model.simulation.view.data_version = model.simulation.view.data_version.wrapping_add(1);
        }
        false
    }

    /// Put the run some tasks were running again in back as it was before
    /// they began. False when no run was being filled.
    pub(super) fn put_filled_run_back(&mut self, model: &mut Model) -> bool {
        let Some(filling) = self.filling.take() else {
            return false;
        };
        let sequence = filling.before.id;
        let Some(run) = model.simulation.retained.run_by_sequence_mut(sequence) else {
            return true;
        };
        let words = match filling.tasks.len() {
            1 => "its task".to_owned(),
            count => format!("its {count} tasks"),
        };
        let replaced = std::mem::replace(run, *filling.before);
        // What the stopped tasks took is not kept: the run is as it was.
        self.clock_run = None;
        self.release(replaced);
        model.simulation.view.data_version = model.simulation.view.data_version.wrapping_add(1);
        let line = format!("Stopped running {words} again: its results are as they were");
        write_run_line(model, Some(sequence), LogSeverity::Warning, &line);
        model.record_anchored(
            LogSeverity::Warning,
            crate::diagnostics::LogSource::Run,
            format!("Run {sequence}: {line}"),
            crate::diagnostics::LogAnchor::ResultRun {
                run_sequence: sequence,
            },
        );
        true
    }
}
