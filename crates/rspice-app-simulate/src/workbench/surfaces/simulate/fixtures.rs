//! What the Simulation Studio's cases seed and open: the active plan's
//! identity and the variable import dialog opened on a sheet. The studio's own cases and the simulate feature's whole-application
//! tests share them.

use crate::product::SimulationPlanId;
use crate::workbench::app_state::Model;
use crate::workbench::slots::SimulateState;
use crate::workbench::state::{DesignVariableImportDraft, SimulationWorkflowDialog};

use super::variable_import::import_draft_for_sheet;

/// The active plan's identity, for tests that seed plan-owned records.
pub fn plan_id(model: &Model) -> crate::product::SimulationPlanId {
    model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance has a stable plan")
        .id()
}

pub fn plan(model: &Model) -> SimulationPlanId {
    model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance owns a stable plan")
        .id()
}

/// Drive the real entry point and hand back the draft it opened on.
pub fn open(
    model: &Model,
    simulate: &mut SimulateState,
    plan_id: SimulationPlanId,
    sheet: &str,
) -> DesignVariableImportDraft {
    let draft = import_draft_for_sheet(model, plan_id, "spec.csv", sheet);
    simulate.simulation_workflow = Some(SimulationWorkflowDialog::DesignVariableImport(draft));
    match simulate.simulation_workflow.clone() {
        Some(SimulationWorkflowDialog::DesignVariableImport(draft)) => draft,
        other => panic!("the import dialog must open, got {other:?}"),
    }
}
