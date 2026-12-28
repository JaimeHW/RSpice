//! Select same on the active sheet, and Find same in design.
//!
//! The object matched against is the one the menu was opened on; a command
//! run another way, by "." or the palette, takes the one object selected, else
//! the object the pointer rests on. Select same replaces the selection with
//! what matches on the active sheet, as far as Edit, Selection filter lets it
//! take, and says on the status line what it took and what the filter kept
//! out. Find same in design hands Find the reference's cell and value, or its
//! label's name, so the design-wide list, Select all hits and Replace take it
//! from there.

use rspice_design::schematic::select_same::{
    PartCell, SameCriterion, SameReference, net_of_wire, select_same,
};
use rspice_schematic_editor::view::pointer_target::PointerTarget;

use super::interaction::live_design_nets;
use super::sheet_visibility::object_is_on_active_sheet;
use crate::state::{SchematicSelectionFilter, Selection, ViewType};
use crate::workbench::app::dialogs::selection::commands::replace_schematic_selection;
use crate::workbench::app_state::Model;
use crate::workbench::slots::DesignState;
use crate::workbench::state::WorkbenchSession;

/// What a command that names no object matches against: the one object
/// selected, else the object the pointer rests on over the canvas.
pub(crate) fn same_reference(state: &DesignState, model: &Model) -> Option<SameReference> {
    let schematic_in_front = matches!(
        model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    );
    if !schematic_in_front {
        return None;
    }
    let document = model.schematic.document();
    SameReference::of_selection(&model.schematic.session.editor.selection)
        .or_else(|| state.canvas_hover_target.and_then(target_reference))
        .filter(|reference| !reference.criteria(document).is_empty())
}

/// The object a pointer target names, when Select same can match by it.
pub(crate) fn target_reference(target: PointerTarget) -> Option<SameReference> {
    match target {
        PointerTarget::Component(id) => Some(SameReference::Part(id)),
        PointerTarget::NetLabel(id) => Some(SameReference::NetLabel(id)),
        PointerTarget::Wire(id) => Some(SameReference::Wire(id)),
        PointerTarget::DesignNote(id) => Some(SameReference::Note(id)),
        PointerTarget::DocumentationShape(id) => Some(SameReference::Shape(id)),
        PointerTarget::Probe(_)
        | PointerTarget::BusTap(_)
        | PointerTarget::Junction(_)
        | PointerTarget::Bus(_) => None,
    }
}

/// Make `reference` the only object selected, as a click on it would.
pub(crate) fn select_only(selection: &mut Selection, reference: SameReference) {
    match reference {
        SameReference::Part(id) => selection.select_only_component(id),
        SameReference::NetLabel(id) => selection.select_only_net_label(id),
        SameReference::Wire(id) => selection.select_only_wire(id),
        SameReference::Note(id) => selection.select_only_design_note(id),
        SameReference::Shape(id) => selection.select_only_documentation_shape(id),
    }
}

/// Why Select same by `criterion` cannot run, if it cannot: no reference
/// to match, or one the criterion does not apply to.
fn select_same_reference_refusal(
    state: &DesignState,
    model: &Model,
    criterion: SameCriterion,
) -> Option<&'static str> {
    let Some(reference) = same_reference(state, model) else {
        return Some("select or point at a part, a net label, a wire, a note or a shape");
    };
    if reference
        .criteria(model.schematic.document())
        .contains(&criterion)
    {
        return None;
    }
    let part = matches!(reference, SameReference::Part(_));
    Some(match criterion {
        SameCriterion::Value if part => "the part has no value",
        SameCriterion::Model if part => "the part names no model",
        SameCriterion::Cell | SameCriterion::Value | SameCriterion::Model => "select a part",
        SameCriterion::Name => "select a net label",
        SameCriterion::Net => "select a wire",
        SameCriterion::Kind => "select a note or a shape",
    })
}

/// Why Select same by `criterion` would select nothing, as
/// [`select_same_reference_refusal`] says it, or because the selection
/// filter keeps out every object that is the same. Nothing changes here:
/// Select same is greyed with it.
pub(crate) fn select_same_refusal(
    state: &DesignState,
    model: &Model,
    criterion: SameCriterion,
) -> Option<&'static str> {
    if let Some(refusal) = select_same_reference_refusal(state, model, criterion) {
        return Some(refusal);
    }
    let filter = state.schematic_selection_filter;
    if filter == SchematicSelectionFilter::default() {
        return None;
    }
    let reference = same_reference(state, model)?;
    let nets = if criterion == SameCriterion::Net {
        live_design_nets(model)
    } else {
        std::sync::Arc::default()
    };
    let found = select_same(
        model.schematic.document(),
        reference,
        criterion,
        &nets,
        |id| object_is_on_active_sheet(model, id),
    );
    let (taken, kept_out) = filtered(found, filter);
    (taken.is_empty() && !kept_out.is_empty())
        .then_some("Edit, Selection filter keeps out every object that is the same")
}

/// Select every object on the active sheet that is the same as the
/// reference by `criterion`, in place of the selection, and say what was
/// taken. The selection filter keeps out what it keeps out of Select all,
/// and the status line names what it kept out.
pub(crate) fn run_select_same(
    state: &DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    criterion: SameCriterion,
) -> bool {
    if let Some(refusal) = select_same_reference_refusal(state, model, criterion) {
        wb.prompt_warning(format!("Nothing selected: {refusal}."));
        return false;
    }
    let Some(reference) = same_reference(state, model) else {
        return false;
    };
    let nets = if criterion == SameCriterion::Net {
        live_design_nets(model)
    } else {
        std::sync::Arc::default()
    };
    let document = model.schematic.document();
    let found = select_same(document, reference, criterion, &nets, |id| {
        object_is_on_active_sheet(model, id)
    });
    let what = matched_by(model, reference, criterion, &nets);
    let (taken, kept_out) = filtered(found, state.schematic_selection_filter);
    if taken.is_empty() {
        wb.prompt(format!(
            "Nothing selected: Edit, Selection filter keeps out {} {what}.",
            counted(&kept_out)
        ));
        return false;
    }
    let headline = format!("Selected {} {what}.", counted(&taken));
    replace_schematic_selection(model, taken);
    wb.prompt(if kept_out.is_empty() {
        headline
    } else {
        format!(
            "{headline} Edit, Selection filter keeps out {}.",
            counted(&kept_out)
        )
    });
    true
}

/// The find "Find same in design" hands Find for the reference: a part's
/// cell and value, or a net label's name.
pub(crate) fn find_same_query(state: &DesignState, model: &Model) -> Result<String, &'static str> {
    let document = model.schematic.document();
    match same_reference(state, model) {
        Some(SameReference::Part(id)) => {
            let part = document
                .components
                .iter()
                .find(|part| part.id == id)
                .ok_or("select a part or a net label")?;
            let cell = PartCell::of(part).name().into_owned();
            let value = part.value.trim();
            Ok(if value.is_empty() {
                format!("cell:{cell}")
            } else {
                format!("cell:{cell} value:{value}")
            })
        }
        Some(SameReference::NetLabel(id)) => document
            .net_labels
            .iter()
            .find(|label| label.id == id)
            .map(|label| format!("label:{}", label.name))
            .ok_or("select a part or a net label"),
        _ => Err("select a part or a net label"),
    }
}

/// What the objects taken share, as the status line finishes its sentence:
/// "of cell Resistor with value 1k", "on net OUT".
fn matched_by(
    model: &Model,
    reference: SameReference,
    criterion: SameCriterion,
    nets: &[rspice_design::connectivity::summary::DesignNet],
) -> String {
    let document = model.schematic.document();
    match reference {
        SameReference::Part(id) => {
            let Some(part) = document.components.iter().find(|part| part.id == id) else {
                return String::new();
            };
            let cell = PartCell::of(part).name().into_owned();
            match criterion {
                SameCriterion::Value => {
                    format!("of cell {cell} with value {}", part.value.trim())
                }
                SameCriterion::Model => format!(
                    "with model {}",
                    rspice_design::schematic::component::instance_model_name(part)
                        .unwrap_or_default()
                ),
                _ => format!("of cell {cell}"),
            }
        }
        SameReference::NetLabel(id) => document
            .net_labels
            .iter()
            .find(|label| label.id == id)
            .map(|label| format!("named {}", label.name))
            .unwrap_or_default(),
        SameReference::Wire(id) => net_of_wire(nets, id).map_or_else(
            || "on the wire's net".to_owned(),
            |net| format!("on net {}", net.name),
        ),
        SameReference::Note(id) => document
            .design_notes
            .iter()
            .find(|note| note.id == id)
            .map(|note| format!("of kind {}", note.kind.label()))
            .unwrap_or_default(),
        SameReference::Shape(id) => document
            .documentation_shapes
            .iter()
            .find(|shape| shape.id == id)
            .map(|shape| format!("of kind {}", shape.kind().label()))
            .unwrap_or_default(),
    }
}

/// `found` split into what `filter` lets the selection take and what it
/// keeps out, by the kinds Edit, Selection filter ticks.
fn filtered(found: Selection, filter: SchematicSelectionFilter) -> (Selection, Selection) {
    let mut sides = [Selection::default(), Selection::default()];
    let side = |admitted: bool| usize::from(!admitted);
    sides[side(filter.instances)].components = found.components;
    sides[side(filter.wires)].wires = found.wires;
    sides[side(filter.labels)].net_labels = found.net_labels;
    sides[side(filter.annotations)].design_notes = found.design_notes;
    sides[side(filter.annotations)].documentation_shapes = found.documentation_shapes;
    let [taken, kept_out] = sides;
    (taken, kept_out)
}

/// What `selection` holds, counted kind by kind: "7 parts", "4 wires and 2
/// net labels".
fn counted(selection: &Selection) -> String {
    let kinds = [
        (selection.components.len(), "part", "parts"),
        (selection.wires.len(), "wire", "wires"),
        (selection.net_labels.len(), "net label", "net labels"),
        (selection.design_notes.len(), "note", "notes"),
        (selection.documentation_shapes.len(), "shape", "shapes"),
    ];
    let words: Vec<String> = kinds
        .iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| format!("{count} {}", if *count == 1 { one } else { many }))
        .collect();
    match words.as_slice() {
        [] => "nothing".to_owned(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}
