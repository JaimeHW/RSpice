//! The plan-editing workflows: clone a plan.
//!
//! Each workflow is a draft that is validated before it is committed, so a
//! dialog can be dismissed at any point without leaving the plan half-edited.
//! The draft also reports who consumes the thing being edited, because these
//! edits are shared across every analysis in the plan.

mod commit;

pub use commit::*;

use super::*;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

pub(super) fn simulation_workflow_dialog(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    // The import's draft holds the whole sheet, so it is moved out and back
    // rather than copied every frame.
    if matches!(
        cx.state.simulation_workflow,
        Some(SimulationWorkflowDialog::DesignVariableImport(_))
    ) && let Some(SimulationWorkflowDialog::DesignVariableImport(draft)) =
        cx.state.simulation_workflow.take()
    {
        super::variable_import::design_variable_import_dialog(ctx, cx, draft);
        return;
    }
    let Some(workflow) = cx.state.simulation_workflow.clone() else {
        return;
    };
    match workflow {
        SimulationWorkflowDialog::CompareTests(draft) => {
            super::tests_compare::compare_dialog(ctx, cx, draft);
        }
        SimulationWorkflowDialog::RunSetup(draft) => {
            super::run_setup_view::run_setup_dialog(ctx, cx, draft);
        }
        SimulationWorkflowDialog::VariableOnDrawings(draft) => {
            super::variable_on_drawings::variable_on_drawings_dialog(ctx, cx, draft);
        }
        // Moved out above.
        SimulationWorkflowDialog::DesignVariableImport(_) => {}
    }
}

/// `base_copy`, then `base_copy_2`, and so on until the registry has no such
/// record.
///
/// Deriving the name here keeps a duplicate a single transaction rather than a
/// dialog opened over a registry that is about to change. `taken` is supplied
/// by the caller because each registry decides its own collision rule; both of
/// them compare case-insensitively, which is how the plan validates uniqueness.
pub(super) fn unique_copy_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let first = format!("{base}_copy");
    if !taken(&first) {
        return first;
    }
    (2u32..)
        .map(|index| format!("{base}_copy_{index}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or(first)
}
