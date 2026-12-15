//! The Monte Carlo table lists occurrences. A tolerance belongs to a
//! component in a drawing, shared by all the drawing's occurrences.

use crate::workbench::{AppState, RSpiceApp};
use rspice_app_state::state::bulk_edit::{
    SelectionBulkProperty, SelectionBulkUnsetBehavior, mutate_component, validate_bulk_value,
};
use rspice_app_state::state::{CellViewRef, Component, InstancePath};
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_workbench::workbench::app::reveal::component_drawn_in;
use rspice_app_workbench::workbench::framework::requests::{
    ToleranceEdit, ToleranceRequest, ToleranceTarget,
};
use rspice_design::hierarchy::ConfigurationExecutionPlan;
use rspice_design::library::folder::LibraryFile;
use rspice_design::schematic::tolerance::{PartTolerance, supports_tolerance};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

pub(super) fn answer(app: &mut RSpiceApp, request: ToleranceRequest) {
    let state = &mut app.state;
    let title = match &request {
        ToleranceRequest::Locate(_) => "Part not shown",
        ToleranceRequest::Apply(_) => "Tolerances not changed",
    };
    if state.platform.project_lifecycle.operation_in_progress() {
        state.report_failure(title, "Wait for the project operation to finish.");
        return;
    }
    if !state.commit_pending_inspector_edit() {
        return;
    }
    let result = match request {
        ToleranceRequest::Locate(target) => locate(state, &target),
        ToleranceRequest::Apply(edits) => apply(app, edits),
    };
    if let Err(why) = result {
        app.state.report_failure(title, why);
    }
}

fn stale(target: &ToleranceTarget) -> String {
    format!(
        "{} or its placements changed. Review the table and try again.",
        target.name
    )
}

/// Use the configured plan again at commit. The project navigator can
/// legitimately use a different configuration from the running test.
fn resolve<'a>(
    model: &'a Model,
    plan: &ConfigurationExecutionPlan,
    target: &ToleranceTarget,
) -> Result<&'a Component, String> {
    let reference = match &target.occurrence {
        Some(path) if !path.is_root() => plan
            .binding(path)
            .map(|binding| binding.resolved_reference())
            .ok_or_else(|| stale(target))?,
        _ => plan.root(),
    };
    if *reference != target.cell_view {
        return Err(stale(target));
    }
    model
        .component_drawn_in(reference, target.component_id)
        .filter(|part| {
            part.name == target.name
                && part.params == target.params
                && supports_tolerance(part.kind)
        })
        .ok_or_else(|| stale(target))
}

fn locate(state: &mut AppState, target: &ToleranceTarget) -> Result<(), String> {
    let projection = state
        .model
        .plan_inspect_design_projection()
        .map_err(|e| e.to_string())?;
    let plan = projection.plan();
    resolve(&state.model, plan, target)?;
    let path = target.occurrence.clone().unwrap_or_else(InstancePath::root);
    let content = &state.model.workspace.content;
    if content.occurrence_path() != path
        || content.active_view != target.cell_view
        || content
            .active_occurrence()
            .is_some_and(|at| at.root != *plan.root())
    {
        // Resolve the whole breadcrumb before opening the first drawing.
        // A repeated master's binding carries its *first* occurrence's
        // name. Descend by the path the user actually picked instead.
        let mut steps = vec![(None, plan.root().clone())];
        let mut prefix = InstancePath::root();
        for segment in path.segments() {
            prefix = prefix.child(segment).map_err(|_| stale(target))?;
            let binding = plan.binding(&prefix).ok_or_else(|| stale(target))?;
            steps.push((Some(segment.clone()), binding.resolved_reference().clone()));
        }
        if steps
            .iter()
            .any(|(_, view)| state.model.cell_view_type(view).is_none())
        {
            return Err(stale(target));
        }
        for (instance, reference) in steps {
            let read_only = state
                .model
                .workspace
                .content
                .open_views
                .iter()
                .any(|open| open.reference == reference && open.read_only_reference);
            state
                .navigation()
                .descend_into_instance(instance, reference.clone());
            if state.model.workspace.content.active_view != reference {
                return Err(stale(target));
            }
            if read_only {
                state
                    .model
                    .workspace
                    .content
                    .set_active_read_only_reference(true);
            }
        }
    }
    if state.model.workspace.content.occurrence_path() != path {
        return Err(stale(target));
    }
    // Use the real sheet's coordinates (the projected design may use
    // offsets). The ordinary reveal also switches sheets before centring.
    component_drawn_in(
        &state.model,
        &mut state.workbench,
        &target.cell_view,
        target.component_id,
        &target.name,
    );
    Ok(())
}

fn writable(model: &Model, reference: &CellViewRef) -> Result<(), String> {
    if let Some(why) = model.drawing_edit_refusal(reference) {
        return Err(why);
    }
    if let Some(holder) = model.live_write_locks.schematic_views.get(&reference.key()) {
        return Err(format!(
            "{} is being edited by {holder}.",
            reference.display_path()
        ));
    }
    if let Some(view) = model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.views.get(&reference.view))
    {
        let file = LibraryFile::cell_view(reference.cell.clone(), view);
        if model
            .library_lock_elsewhere(&reference.library, &file)
            .is_some()
        {
            return Err(format!(
                "{} is locked by another session.",
                reference.display_path()
            ));
        }
    }
    Ok(())
}

fn edited(part: &Component, tolerance: Option<PartTolerance>) -> Result<Component, String> {
    use SelectionBulkProperty::{Tolerance, ToleranceDistribution};
    let (percent, distribution, unset) = match tolerance {
        Some(value) => (
            value.percent.to_string(),
            value.distribution.keyword(),
            SelectionBulkUnsetBehavior::SetExplicitValue,
        ),
        None => (
            String::new(),
            "",
            SelectionBulkUnsetBehavior::RestoreInheritedValue,
        ),
    };
    let mut next = part.clone();
    for (key, value) in [
        (Tolerance, percent.as_str()),
        (ToleranceDistribution, distribution),
    ] {
        let normalized = validate_bulk_value(key, value, unset, None)?;
        mutate_component(&mut next, key, &normalized, unset, None)?;
    }
    Ok(next)
}

struct DrawingEdits {
    reference: CellViewRef,
    placements: usize,
    changes: BTreeMap<u64, (Component, Component)>,
}

fn apply(app: &mut RSpiceApp, edits: Vec<ToleranceEdit>) -> Result<(), String> {
    let state = &mut app.state;
    let model = &mut state.model;
    let design = model
        .plan_inspect_design_projection()
        .map_err(|e| e.to_string())?;
    let plan = design.plan();
    let mut drawings = BTreeMap::new();
    for ToleranceEdit { target, tolerance } in edits {
        let part = resolve(model, plan, &target)?;
        let drawing = drawings
            .entry(target.cell_view.key().to_ascii_lowercase())
            .or_insert_with_key(|key| DrawingEdits {
                reference: target.cell_view.clone(),
                placements: plan
                    .bindings_where(|b| b.resolved_reference().key().eq_ignore_ascii_case(key))
                    .len()
                    .max(1),
                changes: BTreeMap::new(),
            });
        if target.placements != drawing.placements {
            return Err(stale(&target));
        }
        let next = edited(part, tolerance)?;
        if let Some((_, existing)) = drawing.changes.get(&part.id) {
            if next != *existing {
                return Err(format!(
                    "{} is shared. Choose one tolerance for all its placements.",
                    target.name
                ));
            }
        } else {
            drawing.changes.insert(part.id, (part.clone(), next));
        }
    }
    let mut transaction = Vec::new();
    for DrawingEdits {
        reference, changes, ..
    } in drawings.into_values()
    {
        writable(model, &reference)?;
        let pairs: Vec<_> = changes.into_values().filter(|(a, b)| a != b).collect();
        if !pairs.is_empty() {
            transaction.push((reference, pairs));
        }
    }
    let changed = model.replace_part_tolerances(&transaction)?;
    if changed != 0 {
        model.invalidate_source_evidence();
        state.sync_active_schematic_to_workspace();
        app.invalidate_simulation_preflight();
    }
    app.state.prompt(match changed {
        0 => "Part tolerances are unchanged.".to_owned(),
        1 => "Updated the tolerance of one part.".to_owned(),
        count => format!("Updated tolerances for {count} parts."),
    });
    Ok(())
}
