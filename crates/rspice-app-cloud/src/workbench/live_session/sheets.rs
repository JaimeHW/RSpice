//! The drawings of the open project, as a live session reads and writes them.

use std::collections::{BTreeMap, HashSet};

use rspice_design::schematic::clipboard::ClipboardData;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::Schematic;
use rspice_design::schematic::selection::Selection;

use super::documents::Sheet;
use crate::state::{CellViewRef, SchematicSnapshot, SchematicState, SheetId, ViewType};
use crate::workbench::app_state::Model;

/// Changes with every change of a drawing, and of what is on which page of it.
pub(super) type Stamp = (u64, u64);

/// The key of the drawing in front, while one is.
pub(super) fn in_front(model: &Model) -> Option<String> {
    let content = &model.workspace.content;
    content
        .active_view_type()
        .is_some_and(|view| matches!(view, ViewType::Schematic | ViewType::Testbench))
        .then(|| content.active_schematic_reference().key())
}

/// The drawing under the key `view`, unless somebody is in the middle of a
/// gesture on it.
pub(super) fn settled<'a>(model: &'a Model, view: &str) -> Option<&'a Schematic> {
    let drawing = if in_front(model).as_deref() == Some(view) {
        model.schematic.editor_ref().design
    } else {
        model.workspace.content.schematic_buffers.get(view)?
    };
    (drawing.pending_operation_id().is_none()).then_some(drawing)
}

pub(super) fn stamp(model: &Model, view: &str, drawing: &Schematic) -> Stamp {
    let pages = model
        .workspace
        .content
        .design_management
        .sheet_catalog(view);
    (
        drawing.content_stamp(),
        pages.map_or(0, |pages| pages.revision()),
    )
}

/// Which page of the drawing each object is on.
pub(super) fn pages(model: &Model, view: &str) -> BTreeMap<u64, SheetId> {
    let pages = model
        .workspace
        .content
        .design_management
        .sheet_catalog(view);
    pages.map_or_else(BTreeMap::new, |pages| pages.object_assignments().clone())
}

/// Put `sheet` in the place of the drawing under the key `view`. With `step`
/// that is a step that Undo takes back; without, the drawing starts anew.
pub(super) fn show(
    model: &mut Model,
    view: &str,
    sheet: &Sheet,
    step: Option<&str>,
) -> Result<(), String> {
    let snapshot = SchematicSnapshot::capture(sheet.drawing.document());
    if in_front(model).as_deref() == Some(view) {
        replace(&mut model.schematic, &snapshot, step);
    } else {
        let mut drawing = model
            .workspace
            .clone_schematic_editor(view)
            .ok_or("The project has no such sheet.")?;
        replace(&mut drawing, &snapshot, step);
        model
            .workspace
            .insert_schematic_editor(view.to_owned(), drawing);
    }
    put_pages(model, view, &sheet.drawing, &sheet.pages)
}

/// Put each object of `drawing`, the one under the key `view`, on its page.
pub(super) fn put_pages(
    model: &mut Model,
    view: &str,
    drawing: &impl AsRef<SchematicDocument>,
    pages: &BTreeMap<u64, SheetId>,
) -> Result<(), String> {
    let reference = CellViewRef::from_key(view).ok_or("The sheet has no name.")?;
    let content = &mut model.workspace.content;
    let staged = content
        .stage_unowned_objects_for_active_sheet(&reference, drawing, pages)
        .map_err(|error| error.to_string())?;
    if let Some(staged) = staged {
        content
            .publish_sheet_membership(staged)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Put the drawing `with` in the place of `drawing`. See [`show`].
pub(super) fn replace(drawing: &mut SchematicState, with: &SchematicSnapshot, step: Option<&str>) {
    let selected = std::mem::take(&mut drawing.session.editor.selection);
    if let Some(step) = step {
        drawing.begin_operation(step);
        drawing.apply_snapshot(with);
        drawing.end_operation();
    } else {
        drawing.apply_snapshot(with);
        drawing.init_undo_history();
        drawing.session.is_dirty = false;
    }
    let still = |selected: &HashSet<u64>, there: HashSet<u64>| {
        selected.intersection(&there).copied().collect()
    };
    drawing.session.editor.selection = Selection {
        components: still(
            &selected.components,
            with.components.iter().map(|part| part.id).collect(),
        ),
        wires: still(
            &selected.wires,
            with.wires.iter().map(|wire| wire.id).collect(),
        ),
        ..Selection::default()
    };
}

/// Everything on the drawing under the key `view`, to paste elsewhere.
pub(super) fn circuit(model: &Model, view: &str) -> Option<ClipboardData> {
    let mut drawing = if in_front(model).as_deref() == Some(view) {
        model.schematic.clone()
    } else {
        model.workspace.clone_schematic_editor(view)?
    };
    let document = drawing.document();
    let everything = Selection {
        components: document.components.iter().map(|object| object.id).collect(),
        wires: document.wires.iter().map(|object| object.id).collect(),
        buses: document.buses.iter().map(|object| object.id).collect(),
        bus_taps: document.bus_taps.iter().map(|object| object.id).collect(),
        net_labels: document.net_labels.iter().map(|object| object.id).collect(),
        design_notes: document
            .design_notes
            .iter()
            .map(|object| object.id)
            .collect(),
        documentation_shapes: document
            .documentation_shapes
            .iter()
            .map(|object| object.id)
            .collect(),
        probes: document.probes.iter().map(|object| object.id).collect(),
        ..Selection::default()
    };
    drawing.session.editor.selection = everything;
    let copy = drawing.copy_selection();
    (!copy.is_empty()).then_some(copy)
}
