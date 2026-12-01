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
/// page repeats. Returns whether the transaction was adopted, which lets a
/// caller that renamed a record carry the selection onto its new name.
pub(crate) fn commit_plan_change(
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: crate::product::SimulationPlanId,
    detail: &str,
    change: impl FnOnce(
        &mut crate::state::ProjectWorkspace,
        crate::product::SimulationPlanId,
    ) -> Result<(), String>,
) -> bool {
    let step = cx.model.setup_snapshot(SetupParts::PLAN_DATA);
    let mut workspace = cx.model.workspace.clone();
    let mut setup = cx.model.sim_setup.clone();
    let outcome = change(&mut workspace, plan_id)
        .and_then(|()| {
            workspace
                .content
                .validate_simulation_configuration()
                .map_err(|error| error.to_string())
        })
        .and_then(|()| {
            // A change only to what is read from a run leaves the runs
            // current; the plan's model says which changes are.
            setup
                .commit_active_plan_payload_change(
                    detail.to_owned(),
                    cx.model.workspace.content.plan_data(plan_id),
                    workspace.content.plan_data(plan_id),
                )
                .map_err(|error| error.to_string())
        });
    match outcome {
        Ok(receipt) => {
            cx.model.workspace = workspace;
            cx.model.sim_setup = setup;
            // One step of the setup's history, named for the page that took
            // it.
            cx.model
                .record_setup_change(cx.state.simulation_page.label(), step);
            crate::workbench::simulate::invalidate_preflight(cx);
            cx.model.record_plan_receipt(receipt.status_line());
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

pub(super) fn set_workflow_error(draft: &mut impl WorkflowDraft, error: String) {
    draft.set_error(error);
}

impl From<crate::workbench::state::DesignVariableImportDraft> for SimulationWorkflowDialog {
    fn from(draft: crate::workbench::state::DesignVariableImportDraft) -> Self {
        Self::DesignVariableImport(draft)
    }
}
