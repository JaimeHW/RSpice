//! What every workflow shares: one plan-change transaction, the draft trait a
//! dialog's choice is finished through, and each draft's dialog.

use super::*;

/// Adopt one plan-data mutation as a single configuration transaction.
///
/// The workspace and the setup are mutated on clones and adopted only once the
/// change, the configuration validation, and the receipt have all succeeded, so
/// a rejected edit leaves no partial state behind and reports why. Every
/// registry edit routes through here, which is what makes "an edit produces a
/// receipt and invalidates preflight" one rule rather than a convention each
/// page repeats. The step of Undo is named for `page`, the page that lists
/// what changed, wherever the edit was made. Returns whether the
/// transaction was adopted, which lets a caller that renamed a record carry
/// the selection onto its new name.
pub(crate) fn commit_plan_change(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: crate::product::SimulationPlanId,
    page: crate::state::SimulationPage,
    detail: &str,
    change: impl FnOnce(
        &mut crate::state::ProjectWorkspace,
        crate::product::SimulationPlanId,
    ) -> Result<(), String>,
) -> bool {
    match cx
        .model
        .commit_plan_payload(plan_id, detail, page.label(), change)
    {
        Ok(()) => {
            crate::workbench::simulate::invalidate_preflight(cx);
            true
        }
        Err(error) => {
            crate::workbench::simulate::record_plan_refusal(cx, error);
            false
        }
    }
}

pub fn finish_workflow_choice<D>(
    cx: &mut Cx<'_, SimulateFeature>,
    choice: DialogChoice,
    mut draft: D,
    commit: fn(&mut Cx<'_, SimulateFeature>, &D) -> Result<String, String>,
) where
    D: Clone + Into<SimulationWorkflowDialog> + WorkflowDraft,
{
    match choice {
        DialogChoice::Primary => match commit(cx, &draft) {
            Ok(message) => {
                cx.state.simulation_workflow = None;
                cx.wb.prompt(message);
            }
            Err(error) => {
                set_workflow_error(&mut draft, error);
                cx.state.simulation_workflow = Some(draft.into());
            }
        },
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            cx.state.simulation_workflow = None;
        }
        DialogChoice::None | DialogChoice::Secondary => {
            cx.state.simulation_workflow = Some(draft.into());
        }
    }
}

pub trait WorkflowDraft {
    fn set_error(&mut self, error: String);
}

impl WorkflowDraft for crate::workbench::state::DesignVariableImportDraft {
    fn set_error(&mut self, error: String) {
        self.validation_error = Some(error);
    }
}

impl WorkflowDraft for crate::workbench::state::VariableOnDrawingsDraft {
    fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }
}

pub(super) fn set_workflow_error(draft: &mut impl WorkflowDraft, error: String) {
    draft.set_error(error);
}

impl From<crate::workbench::state::VariableOnDrawingsDraft> for SimulationWorkflowDialog {
    fn from(draft: crate::workbench::state::VariableOnDrawingsDraft) -> Self {
        Self::VariableOnDrawings(draft)
    }
}

impl From<crate::workbench::state::DesignVariableImportDraft> for SimulationWorkflowDialog {
    fn from(draft: crate::workbench::state::DesignVariableImportDraft) -> Self {
        Self::DesignVariableImport(draft)
    }
}
