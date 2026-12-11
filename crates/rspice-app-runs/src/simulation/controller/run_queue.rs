//! Runs waiting for the running one to end.
//!
//! Run while a run goes is not refused: the press is checked and prepared as
//! any press is, against the design and the test as they stand then, and the
//! run it makes waits behind the running one, as the enabled tests do. When the
//! running run ends and its tasks have stopped, the first waiting run
//! starts. A waiting run can be removed before it starts.

use super::*;
use crate::simulation::execution::AuthorizedRunDispatch;

/// A run, or the enabled tests' runs, waiting for the running one to end.
#[allow(
    clippy::large_enum_variant,
    reason = "a waiting run is moved once, into the queue and out of it"
)]
pub(super) enum QueuedWork {
    Run {
        ticket: u64,
        name: String,
        dispatch: AuthorizedRunDispatch,
        prepared_deck: Option<run_inputs::PreparedDeck>,
        /// Some tasks of an ended run, run again.
        again: Option<super::run_again::RunAgain>,
    },
    Campaign {
        ticket: u64,
        tasks: usize,
        campaign: ActiveSimulationCampaign,
    },
}

impl QueuedWork {
    const fn ticket(&self) -> u64 {
        match self {
            Self::Run { ticket, .. } | Self::Campaign { ticket, .. } => *ticket,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Run { name, .. } => name,
            Self::Campaign { .. } => "Enabled tests",
        }
    }

    fn summary(&self) -> crate::state::QueuedRun {
        crate::state::QueuedRun {
            ticket: self.ticket(),
            name: self.name().to_owned(),
            tasks: match self {
                Self::Run { dispatch, .. } => dispatch.task_count(),
                Self::Campaign { tasks, .. } => *tasks,
            },
        }
    }
}

impl SimulationController {
    /// The number the next run queued is named by while it waits.
    pub(super) fn take_queue_ticket(&mut self) -> u64 {
        let ticket = self.next_queue_ticket;
        self.next_queue_ticket = self.next_queue_ticket.wrapping_add(1);
        ticket
    }

    /// Put the run `dispatch` prepared behind the running one.
    pub(super) fn queue_run(
        &mut self,
        state: &mut impl RunHost,
        dispatch: AuthorizedRunDispatch,
        prepared_deck: Option<run_inputs::PreparedDeck>,
    ) {
        // The deck a waiting run reads is the one in front as Run was
        // pressed, which it is named by however the editor changes after.
        let prepared_deck = prepared_deck.map(|mut deck| {
            if deck.pressed.is_none() {
                deck.pressed = state
                    .manual_deck()
                    .map(crate::simulation::ManualDeckCopy::of);
            }
            deck
        });
        let name = dispatch
            .simulation_plan_id()
            .and_then(|id| state.model().sim_setup.plan_name(id))
            .map(|name| name.as_str().to_owned())
            .or_else(|| {
                prepared_deck
                    .as_ref()
                    .and_then(|deck| deck.pressed.as_ref())
                    .map(|deck| deck.name.clone())
            })
            .unwrap_or_else(|| "The deck".to_owned());
        let ticket = self.take_queue_ticket();
        state.model_mut().record(
            LogSeverity::Info,
            crate::diagnostics::LogSource::Run,
            format!("{name} waits for the running run to end, then runs"),
        );
        self.run_queue.push_back(QueuedWork::Run {
            ticket,
            name,
            dispatch,
            prepared_deck,
            again: None,
        });
        self.publish_pool(state.model_mut());
    }

    /// Put the enabled tests behind the running run.
    pub(super) fn queue_campaign(
        &mut self,
        model: &mut Model,
        campaign: ActiveSimulationCampaign,
        tasks: usize,
    ) {
        let ticket = self.take_queue_ticket();
        model.record(
            LogSeverity::Info,
            crate::diagnostics::LogSource::Run,
            "The enabled tests wait for the running run to end, then run",
        );
        self.run_queue.push_back(QueuedWork::Campaign {
            ticket,
            tasks,
            campaign,
        });
        self.publish_pool(model);
    }

    /// Start the first waiting run once the running one has ended and its
    /// stopped tasks have ended too, so the runs never share the machine.
    pub(super) fn start_queued_work(&mut self, state: &mut impl RunHost) {
        if self.batch_in_flight()
            || self.active_campaign.is_some()
            || !self.pool.stopping.is_empty()
            || self.finishing.is_some()
        {
            return;
        }
        let Some(work) = self.run_queue.pop_front() else {
            return;
        };
        self.design_execution_epoch = state.model().design_execution_epoch;
        match work {
            QueuedWork::Run {
                dispatch,
                prepared_deck,
                again,
                ..
            } => {
                if let Err(error) =
                    self.start_authorized_dispatch(state, dispatch, None, prepared_deck, again)
                {
                    let model = state.model_mut();
                    model.record(
                        LogSeverity::Error,
                        crate::diagnostics::LogSource::Run,
                        format!("The run could not start: {error}"),
                    );
                    model.simulation.execution.status = "Run blocked".to_owned();
                }
            }
            QueuedWork::Campaign { mut campaign, .. } => {
                // Its time is from when it starts, not from when it was queued.
                campaign.started = crate::time_compat::Instant::now();
                self.active_campaign = Some(campaign);
                if let Err(error) = self.dispatch_next_campaign_member(state) {
                    state.model_mut().record(
                        LogSeverity::Error,
                        crate::diagnostics::LogSource::Run,
                        format!("The enabled tests could not start: {error}"),
                    );
                }
            }
        }
        self.publish_pool(state.model_mut());
    }

    /// Remove the waiting run the reader asked to remove.
    pub(super) fn cancel_queued_run_asked(&mut self, state: &mut impl RunHost) {
        let Some(ticket) = state
            .model_mut()
            .simulation
            .execution
            .cancel_queued_run
            .take()
        else {
            return;
        };
        let Some(at) = self
            .run_queue
            .iter()
            .position(|work| work.ticket() == ticket)
        else {
            return;
        };
        let removed = self.run_queue.remove(at).expect("the position was found");
        state.model_mut().record(
            LogSeverity::Info,
            crate::diagnostics::LogSource::Run,
            format!("{} was removed before it ran", removed.name()),
        );
        self.publish_pool(state.model_mut());
    }

    /// State what solves and what waits where the run's tables read it, and
    /// keep in the run when each of its ended tasks ran.
    pub(super) fn publish_pool(&self, model: &mut Model) {
        let started = self.started_tasks();
        self.keep_task_times(model, &started);
        let execution = &mut model.simulation.execution;
        if execution.started_tasks != started {
            execution.started_tasks = started;
        }
        let queued = self
            .run_queue
            .iter()
            .map(QueuedWork::summary)
            .collect::<Vec<_>>();
        if execution.queued_runs != queued {
            execution.queued_runs = queued;
        }
        let tests = self.queued_tests();
        if execution.queued_tests != tests {
            execution.queued_tests = tests;
        }
    }

    /// The tests whose runs wait to start, first to start first: the
    /// enabled tests the running campaign has not reached, then each
    /// waiting run's test, or its campaign's.
    fn queued_tests(&self) -> Vec<crate::product::SimulationPlanId> {
        let campaign = |campaign: &ActiveSimulationCampaign| {
            campaign
                .pending
                .iter()
                .filter_map(|member| member.snapshot.simulation_plan_id())
                .collect::<Vec<_>>()
        };
        let mut tests = self
            .active_campaign
            .as_ref()
            .map_or_else(Vec::new, campaign);
        for work in &self.run_queue {
            match work {
                QueuedWork::Run { dispatch, .. } => tests.extend(dispatch.simulation_plan_id()),
                QueuedWork::Campaign {
                    campaign: waiting, ..
                } => {
                    tests.extend(campaign(waiting));
                }
            }
        }
        tests
    }
}
