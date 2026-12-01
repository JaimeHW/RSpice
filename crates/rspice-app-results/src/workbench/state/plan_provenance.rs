//! What a retained run says about the test that made it.
//!
//! Two surfaces render this claim — the dataset manifest and the results
//! inspector — and one command acts on it. Resolving it here, over the
//! simulation history and the project's tests rather than over the
//! application root, is what lets the read-only documents ask the same
//! question the dispatcher answers without any of them reaching up a layer
//! for it.

use crate::product::{AnalysisInstanceId, RunId, SimulationPlanId};
use crate::simulation::plan::SimulationPlan;
use crate::state::{AnalysisResultProvenance, SimulationState};
use crate::workbench::app_state::Model;
use rspice_app_state::workbench::app_state::sim_setup::SimSetupState;
use rspice_simulation_contract::run_setup::TestSetup;

/// Where "Open producing test" lands, once it is known to land at all.
pub(crate) struct ProducingPlanHop {
    /// The test that made the run, whether it is the open one or not.
    pub(crate) test: SimulationPlanId,
    /// The analysis to select on arrival, when the test still holds the one
    /// that made the selected result.
    pub(crate) instance: Option<AnalysisInstanceId>,
    /// The run it hops from.
    run: RunId,
    /// What the status bar says on arrival of the test and the analysis.
    arrival: String,
}

impl ProducingPlanHop {
    /// What the status bar says on arrival: the test by name, the analysis
    /// selected, and what the reader is owed when that analysis is gone or
    /// the test has been edited since the run.
    pub(crate) fn note(&self, model: &Model) -> String {
        if edited_since(model, self.run) == Some(true) {
            format!("{} The test has been edited since this run.", self.arrival)
        } else {
            self.arrival.clone()
        }
    }
}

/// Resolve the hop from the active retained run back to the test that made
/// it, the open test or any other.
///
/// Fails closed with the exact reason, which the disabled control shows and
/// the refusal repeats: an imported dataset, a run of a deck, and a test
/// since deleted are three different facts, and collapsing them into
/// "unavailable" tells the reader nothing.
pub(crate) fn producing_plan_hop(
    simulation: &SimulationState,
    setup: &SimSetupState,
) -> Result<ProducingPlanHop, &'static str> {
    let run = simulation.active_run().ok_or("no run is selected")?;
    let test = run
        .prepared_receipt()
        .ok_or("this run was imported, so no test made it")?
        .simulation_plan_id()
        .ok_or("this run was made by a deck, not a test")?;
    let (name, plan) =
        producing_test(setup, test).ok_or("the test that made this run was deleted")?;
    let produced_by = simulation
        .active_analysis()
        .and_then(|analysis| analysis.provenance.as_ref())
        .map(AnalysisResultProvenance::authored_source_instance_id);
    let produced_by_name = produced_by
        .and_then(|id| plan.instance(id))
        .map(|entry| entry.display_name().to_owned());
    let (instance, arrival) = match (produced_by, produced_by_name) {
        (Some(id), Some(analysis)) => (
            Some(id),
            format!("Opened {name}, with {analysis} selected."),
        ),
        (Some(_), None) => (
            None,
            format!("Opened {name}. The analysis that made this result is no longer in it."),
        ),
        (None, _) => (
            None,
            format!("Opened {name}. This result does not record which analysis made it."),
        ),
    };
    Ok(ProducingPlanHop {
        test,
        instance,
        run: run.run_id,
        arrival,
    })
}

/// Whether the test that made the run `run` has been edited since, read off
/// the setup the run kept against the test as it stands. `None` where that
/// cannot be said: the run kept no setup, or its test is gone.
pub(crate) fn edited_since(model: &Model, run: RunId) -> Option<bool> {
    let (_, ran) = model.run_setup(run).ok()?;
    let now = TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        ran.test(),
    )
    .ok()?;
    Some(rspice_simulation_contract::setup_compare::differ(
        &ran, &now,
    ))
}

/// The name and plan of the test `id`: the open one, or one the list keeps.
fn producing_test(setup: &SimSetupState, id: SimulationPlanId) -> Option<(&str, &SimulationPlan)> {
    if let Some(open) = setup
        .stable_analysis_plan()
        .ok()
        .filter(|open| open.id() == id)
    {
        return Some((setup.active_plan_name().as_str(), open));
    }
    setup
        .inactive_plans()
        .iter()
        .find(|stored| stored.id() == id)
        .map(|stored| (stored.name().as_str(), stored.analysis_plan()))
}

/// Why the run in view cannot be traced back to a test, if it cannot.
///
/// The read-only surfaces use this to disable their own control with the same
/// sentence the command would have refused with, so the reason is on screen
/// before the click rather than in the console after it.
pub(crate) fn producing_plan_block(
    simulation: &SimulationState,
    setup: &SimSetupState,
) -> Option<&'static str> {
    producing_plan_hop(simulation, setup).err()
}
