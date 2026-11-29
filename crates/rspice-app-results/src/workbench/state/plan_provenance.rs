//! What a retained run says about the test that made it.
//!
//! Two surfaces render this claim — the dataset manifest and the results
//! inspector — and one command acts on it. Resolving it here, over the
//! simulation history and the project's tests rather than over the
//! application root, is what lets the read-only documents ask the same
//! question the dispatcher answers without any of them reaching up a layer
//! for it.

use crate::product::{AnalysisInstanceId, SimulationPlanId};
use crate::simulation::plan::SimulationPlan;
use crate::state::{AnalysisResultProvenance, SimulationState};
use rspice_app_state::workbench::app_state::sim_setup::SimSetupState;

/// Where "Open producing test" lands, once it is known to land at all.
pub(crate) struct ProducingPlanHop {
    /// The test that made the run, whether it is the open one or not.
    pub(crate) test: SimulationPlanId,
    /// The analysis to select on arrival, when the test still holds the one
    /// that made the selected result.
    pub(crate) instance: Option<AnalysisInstanceId>,
    /// What the status bar says on arrival: the test by name, the analysis
    /// selected, and what the reader is owed when that analysis is gone or
    /// the test has changed since the run.
    pub(crate) note: String,
}

/// Resolve the hop from the active retained run back to the test that made
/// it, the open test or any other.
///
/// Fails closed with the exact reason, which the disabled control shows and
/// the refusal repeats: a run made before runs recorded their test, a run of
/// a deck, and a test since deleted are three different facts, and
/// collapsing them into "unavailable" tells the reader nothing.
pub(crate) fn producing_plan_hop(
    simulation: &SimulationState,
    setup: &SimSetupState,
) -> Result<ProducingPlanHop, &'static str> {
    let run = simulation.active_run().ok_or("no run is selected")?;
    let test = run
        .prepared_receipt()
        .ok_or("this run does not record the test that made it")?
        .simulation_plan_id()
        .ok_or("this run was made by a deck, not a test")?;
    let (name, plan) =
        producing_test(setup, test).ok_or("the test that made this run was deleted")?;
    let provenance = simulation
        .active_analysis()
        .and_then(|analysis| analysis.provenance.as_ref());
    let produced_by = provenance.map(AnalysisResultProvenance::authored_source_instance_id);
    // The test is the same object; it may not be the same version of it. The
    // task's provenance retains the revision it was prepared from, so a test
    // edited since the run can be said to have moved on rather than presented
    // as the thing that produced these numbers.
    let moved_on = provenance
        .map(AnalysisResultProvenance::source_revision)
        .is_some_and(|prepared| !plan.is_current_for(prepared));
    let produced_by_name = produced_by
        .and_then(|id| plan.instance(id))
        .map(|entry| entry.display_name().to_owned());
    let (instance, mut note) = match (produced_by, produced_by_name) {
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
    if moved_on {
        note.push_str(" The test has changed since this run.");
    }
    Ok(ProducingPlanHop {
        test,
        instance,
        note,
    })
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
