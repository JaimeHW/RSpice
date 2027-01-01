//! The tests Run enabled tests runs, and its press.

use super::SimulateFeature;
use crate::product::SimulationPlanId;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;

/// The project's enabled tests, in the tests list's order.
#[must_use]
pub fn enabled_tests(model: &Model) -> Vec<SimulationPlanId> {
    let setup = &model.sim_setup;
    if setup.stable_analysis_plan().is_err() {
        return Vec::new();
    }
    setup
        .plan_order()
        .into_iter()
        .filter(|id| setup.plan_enabled(*id).unwrap_or(true))
        .collect()
}

/// Have the enabled tests checked and prepared; those that can start do once
/// all of them have been.
pub(super) fn run_enabled_tests(cx: &mut Cx<'_, SimulateFeature>) {
    let tests = enabled_tests(cx.model);
    let (mut host, controller) = super::run_host::run_host(cx);
    rspice_app_runs::workbench::enabled_tests::start(&mut host, controller, &tests);
}
