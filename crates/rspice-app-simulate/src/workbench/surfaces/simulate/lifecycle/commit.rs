//! Committing an edited draft, or one analysis's solver overrides, to the plan.

use super::*;
use rspice_simulation_contract::field_expressions::brace_expressions;

/// Commit `draft` as the settings of the analysis `id`: one step of the
/// setup's history, and one plain line in the Console naming what changed.
/// `field` is the label of the field the value was typed in, when it was.
pub(crate) fn commit_draft(
    cx: &mut Cx<'_, SimulateFeature>,
    id: AnalysisInstanceId,
    mut draft: AnalysisDraft,
    field: Option<&str>,
) {
    brace_expressions(&mut draft);
    let before = committed(cx.model, id, |instance| instance.draft().clone());
    if before
        .as_ref()
        .is_some_and(|(_, held)| super::drafts::same_draft(held, &draft))
    {
        return;
    }
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let result = match cx.model.sim_setup.stable_analysis_plan_mut() {
        Ok(plan) => plan
            .edit(id, |target| target.clone_from(&draft))
            .map_err(|error| error_sentence(plan, &error)),
        Err(error) => Err(error),
    };
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    match result {
        Ok(((), receipt)) => {
            invalidate_after_analysis_edit(cx);
            let line = before.map_or_else(
                || receipt_line(&receipt),
                |(name, before)| edit_line(&name, field, &before, &draft),
            );
            cx.model.record_plan_receipt(line);
        }
        Err(error) => record_failure(cx, &error),
    }
}

/// Commit `edits`, each the new settings of one analysis, as one step of the
/// setup's history: the editor of several analyses writes one field into
/// each of them. All of them or none: a refusal of any leaves the plan as
/// it was. Each analysis that changed leaves its own plain line in the
/// Console, naming `field`.
pub(crate) fn commit_drafts(
    cx: &mut Cx<'_, SimulateFeature>,
    mut edits: Vec<(AnalysisInstanceId, AnalysisDraft)>,
    field: &str,
) -> Result<(), String> {
    for (_, draft) in &mut edits {
        brace_expressions(draft);
    }
    let before = edits
        .iter()
        .map(|(id, _)| committed(cx.model, *id, |instance| instance.draft().clone()))
        .collect::<Vec<_>>();
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let result = match cx.model.sim_setup.stable_analysis_plan_mut() {
        Ok(plan) => {
            let mut candidate = plan.clone();
            match edits.iter().try_for_each(|(id, draft)| {
                candidate
                    .edit(*id, |target| target.clone_from(draft))
                    .map(|_| ())
            }) {
                Ok(()) => {
                    *plan = candidate;
                    Ok(())
                }
                Err(error) => Err(error_sentence(&candidate, &error)),
            }
        }
        Err(error) => Err(error),
    };
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    match result {
        Ok(()) => {
            invalidate_after_analysis_edit(cx);
            for ((_, draft), before) in edits.iter().zip(before) {
                if let Some((name, before)) = before {
                    cx.model
                        .record_plan_receipt(edit_line(&name, Some(field), &before, draft));
                }
            }
            Ok(())
        }
        Err(error) => {
            record_failure(cx, &error);
            Err(error)
        }
    }
}

/// Commit one analysis's departures from the plan's solver policy.
///
/// Deliberately the same shape as [`commit_draft`]: a numerical override is a
/// plan mutation like any other, so it is one step of the setup's history,
/// refreshes the projections, and invalidates preflight through the one path
/// every editor uses. A refusal leaves the plan untouched and is reported
/// verbatim, because the reason names which owner already holds the value.
pub(crate) fn commit_numeric_override(
    cx: &mut Cx<'_, SimulateFeature>,
    id: AnalysisInstanceId,
    record: Option<crate::simulation::plan::AnalysisNumericOverride>,
) -> Result<(), String> {
    let before = committed(cx.model, id, |instance| {
        instance.numeric_override().cloned()
    });
    let step = cx.model.setup_snapshot(SetupParts::ANALYSES);
    let result = match cx.model.sim_setup.stable_analysis_plan_mut() {
        Ok(plan) => plan
            .set_numeric_override(id, record)
            .map_err(|error| error_sentence(plan, &error)),
        Err(error) => Err(error),
    };
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), step);
    match result {
        Ok(receipt) => {
            invalidate_after_analysis_edit(cx);
            let after = committed(cx.model, id, |instance| {
                instance.numeric_override().cloned()
            });
            let line = match (before, after) {
                (Some((name, before)), Some((_, after))) => {
                    options_line(&name, before.as_ref(), after.as_ref())
                }
                _ => receipt_line(&receipt),
            };
            cx.model.record_plan_receipt(line);
            Ok(())
        }
        Err(error) => {
            record_failure(cx, &error);
            Err(error)
        }
    }
}

/// What `read` takes from the analysis `id` as the plan holds it, beside the
/// name it shows under.
fn committed<T>(
    model: &Model,
    id: AnalysisInstanceId,
    read: impl FnOnce(&crate::simulation::plan::AnalysisInstance) -> T,
) -> Option<(String, T)> {
    let plan = model.sim_setup.stable_analysis_plan().ok()?;
    let instance = plan.instance(id)?;
    Some((instance.display_name().to_owned(), read(instance)))
}
