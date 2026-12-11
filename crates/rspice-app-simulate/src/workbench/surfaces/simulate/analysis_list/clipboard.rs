//! Copying analyses out of a test's list and pasting them into it or into
//! another test.

use super::*;
use rspice_simulation_contract::numeric_override::AnalysisNumericOverride;

/// One analysis as it was copied: everything that makes it that analysis,
/// and nothing that ties it to the test it came from.
#[derive(Debug, Clone)]
pub(in crate::workbench::surfaces::simulate) struct CopiedAnalysis {
    draft: AnalysisDraft,
    /// The name it was given; `None` when it was shown by its kind.
    name: Option<String>,
    enabled: bool,
    run_at: AnalysisRunAt,
    numeric_override: Option<AnalysisNumericOverride>,
    /// The test it was copied from, whose run set its chosen points name.
    plan: SimulationPlanId,
}

/// Copy `ids`, in plan order, so an analysis comes before the ones that use
/// it when they are pasted. Returns their names, one a line, for the
/// system clipboard.
pub(super) fn copy_analyses(
    cx: &mut Cx<'_, SimulateFeature>,
    ids: &[AnalysisInstanceId],
) -> String {
    let Ok(plan) = cx.model.sim_setup.stable_analysis_plan() else {
        return String::new();
    };
    let copied = plan
        .instances()
        .iter()
        .filter(|instance| ids.contains(&instance.id()))
        .map(|instance| CopiedAnalysis {
            draft: instance.draft().clone(),
            name: instance.name().map(str::to_owned),
            enabled: instance.enabled(),
            run_at: instance.run_at().clone(),
            numeric_override: instance.numeric_override().cloned(),
            plan: plan.id(),
        })
        .collect::<Vec<_>>();
    let names = plan
        .instances()
        .iter()
        .filter(|instance| ids.contains(&instance.id()))
        .map(|instance| instance.display_name().to_owned())
        .collect::<Vec<_>>()
        .join("\n");
    if !copied.is_empty() {
        cx.state.analysis_list.clipboard = copied;
    }
    names
}

/// A name for a pasted analysis that no other analysis of the plan holds:
/// its own, else its own with the first free number after it.
fn free_name(
    plan: &crate::simulation::plan::SimulationPlan,
    id: AnalysisInstanceId,
    name: &str,
) -> String {
    if plan.instance_name_refusal(id, name).is_none() {
        return name.to_owned();
    }
    (2..)
        .map(|number| format!("{name}_{number}"))
        .find(|candidate| plan.instance_name_refusal(id, candidate).is_none())
        .unwrap_or_else(|| name.to_owned())
}

/// Paste what was copied at the end of the open test's plan, as one step of
/// the setup's Undo. An analysis that uses another is bound to the nearest
/// one before it that it can use, which is the one pasted with it when they
/// were copied together. Points chosen in another test's run set are not
/// this test's: such an analysis runs at all points here.
pub(super) fn paste_analyses(cx: &mut Cx<'_, SimulateFeature>) {
    let copied = cx.state.analysis_list.clipboard.clone();
    if copied.is_empty() {
        return;
    }
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let mut pasted = Vec::new();
    let mut failure = None;
    for analysis in &copied {
        let result = match cx.model.sim_setup.stable_analysis_plan_mut() {
            Ok(plan) => paste_one(plan, analysis),
            Err(error) => Err(error),
        };
        match result {
            Ok(id) => pasted.push(id),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    if let Some(last) = pasted.last() {
        invalidate_after_analysis_edit(cx);
        cx.state.active_analysis_instance = Some(*last);
        let names = cx
            .model
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .map(|plan| {
                pasted
                    .iter()
                    .filter_map(|id| plan.instance(*id))
                    .map(|instance| instance.display_name().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        cx.model.record_plan_receipt(format!("Pasted {names}"));
    }
    if let Some(error) = failure {
        record_failure(cx, &error);
    }
}

/// Why pasting `copied` at the end of `plan` would be refused, tried on a
/// copy of it.
pub(super) fn paste_refusal(
    plan: &crate::simulation::plan::SimulationPlan,
    copied: &[CopiedAnalysis],
) -> Option<String> {
    let mut copy = plan.clone();
    copied
        .iter()
        .find_map(|analysis| paste_one(&mut copy, analysis).err())
}

/// Add one copied analysis to the end of `plan`.
fn paste_one(
    plan: &mut crate::simulation::plan::SimulationPlan,
    analysis: &CopiedAnalysis,
) -> Result<AnalysisInstanceId, String> {
    // A refusal names the analyses in the plan it was refused against.
    fn fail(
        plan: &crate::simulation::plan::SimulationPlan,
        error: &rspice_simulation_contract::plan_model::AnalysisPlanError,
    ) -> String {
        rspice_simulation_contract::plan_dependency::error_sentence(plan, error)
    }
    let kind = analysis.draft.kind();
    let (id, _) = plan
        .insert_at(kind, plan.instances().len())
        .map_err(|error| fail(plan, &error))?;
    let draft = analysis.draft.clone();
    plan.edit(id, move |held| *held = draft)
        .map_err(|error| fail(plan, &error))?;
    if let Some(name) = &analysis.name {
        let name = free_name(plan, id, name);
        plan.set_instance_name(id, &name)
            .map_err(|error| fail(plan, &error))?;
    }
    if analysis.numeric_override.is_some() {
        plan.set_numeric_override(id, analysis.numeric_override.clone())
            .map_err(|error| fail(plan, &error))?;
    }
    let run_at = match &analysis.run_at {
        AnalysisRunAt::SelectedPoints(_) if analysis.plan != plan.id() => AnalysisRunAt::AllPoints,
        run_at => run_at.clone(),
    };
    if !run_at.is_all_points() {
        plan.set_run_at(id, run_at)
            .map_err(|error| fail(plan, &error))?;
    }
    if !plan.required_prerequisite_roles(id).is_empty() {
        // A role nothing before it can fill stays a finding on its row.
        let _ = plan.auto_bind_dependencies(id);
    }
    if !analysis.enabled {
        plan.set_enabled(id, false)
            .map_err(|error| fail(plan, &error))?;
    }
    Ok(id)
}
