//! The drawings of the open project, as a live session reads and writes them.

use std::collections::HashSet;
use std::ops::Range;

use rspice_design::schematic::change::{Change, Drawing, DrawingView, ObjectChange, Pages, Placed};
use rspice_design::schematic::clipboard::ClipboardData;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::Schematic;
use rspice_design::schematic::selection::Selection;

use crate::state::{SchematicSnapshot, SchematicState};
use crate::workbench::app_state::Model;

/// Changes with every change of a drawing, of what is on which page of it and
/// of the numbers of its nets.
pub(super) type Stamp = (u64, u64, Option<u64>);

/// The ids that this person's new objects get, and how far they are given
/// out. Nobody else in the session gives them.
#[derive(Default)]
pub(super) struct Ids {
    range: Option<Range<u64>>,
    given: u64,
}

impl Ids {
    /// See that every drawing of the project gives ids from `range`.
    pub fn give(&mut self, model: &mut Model, range: Range<u64>) {
        if self.range.as_ref() != Some(&range) {
            self.range = Some(range);
            self.given = 0;
        }
        self.given = model.give_ids_from(self.range.as_ref(), self.given);
    }
}

/// The key of the drawing in front, while one is.
pub(super) fn in_front(model: &Model) -> Option<String> {
    model.drawing_in_front()
}

/// The drawing under the key `view`, unless somebody is in the middle of a
/// gesture on it.
pub(super) fn settled<'a>(model: &'a Model, view: &str) -> Option<&'a Schematic> {
    (model.drawing_under(view)).filter(|drawing| drawing.pending_operation_id().is_none())
}

pub(super) fn stamp(model: &Model, view: &str, drawing: &Schematic) -> Stamp {
    let pages = model
        .workspace
        .content
        .design_management
        .sheet_catalog(view);
    let numbers = (in_front(model).as_deref() == Some(view))
        .then(|| model.schematic.net_numbers_kept_at())
        .flatten();
    (
        drawing.content_stamp(),
        pages.map_or(0, |pages| pages.revision()),
        numbers,
    )
}

/// Which page of the drawing under the key `view` each object is on. The
/// project here may not have a page yet that an object is on, as the host
/// `told`.
pub(super) fn pages(model: &Model, view: &str, told: &Pages) -> Pages {
    let mut pages = model.pages_of(view);
    let catalogs = &model.workspace.content.design_management;
    let catalog = catalogs.sheet_catalog(view);
    let there: HashSet<_> = (catalog.into_iter())
        .flat_map(|catalog| catalog.sheets().iter().map(|page| page.id()))
        .collect();
    let unknown = told.iter().filter(|(_, page)| !there.contains(page));
    pages.extend(unknown.map(|(id, page)| (*id, *page)));
    pages
}

/// Put `sheet` in the place of the drawing under the key `view`, which starts
/// anew.
pub(super) fn show(model: &mut Model, view: &str, sheet: DrawingView<'_>) -> Result<(), String> {
    let snapshot = SchematicSnapshot::capture(sheet.document);
    if in_front(model).as_deref() == Some(view) {
        model.schematic.cancel_operation();
        replace(&mut model.schematic, &snapshot);
    } else {
        let mut drawing = model
            .workspace
            .clone_schematic_editor(view)
            .ok_or("The project has no such sheet.")?;
        replace(&mut drawing, &snapshot);
        model
            .workspace
            .insert_schematic_editor(view.to_owned(), drawing);
    }
    put_pages(model, view, sheet.pages)
}

/// Put each object of the drawing under the key `view` on its page.
pub(super) fn put_pages(model: &mut Model, view: &str, pages: &Pages) -> Result<(), String> {
    (model.workspace.content)
        .put_objects_on_sheets(view, pages)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Put the drawing `with` in the place of `drawing`, which starts anew.
pub(super) fn replace(drawing: &mut SchematicState, with: &SchematicSnapshot) {
    let selected = std::mem::take(&mut drawing.session.editor.selection);
    drawing.apply_snapshot(with);
    drawing.init_undo_history();
    drawing.session.is_dirty = false;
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

/// What `changes` drew, as they left it, to paste elsewhere.
pub(super) fn circuit(changes: &[Change]) -> Option<ClipboardData> {
    let mut drawn: Vec<(u64, Option<Placed>)> = Vec::new();
    for one in changes.iter().flat_map(Change::objects) {
        drawn.retain(|(id, _)| *id != one.id);
        drawn.push((one.id, one.after.clone()));
    }
    let objects = (drawn.into_iter())
        .filter_map(|(id, left)| {
            let object = left?.object;
            Some(ObjectChange::new(
                id,
                None,
                Some(Placed { object, page: None }),
            ))
        })
        .collect();
    let mut drawing = SchematicState::from_document(on_paper(objects)?);
    drawing.session.editor.selection = everything(drawing.document());
    let copy = drawing.copy_selection();
    (!copy.is_empty()).then_some(copy)
}

/// What people call the object `id`, as `change` found it or left it.
pub(super) fn name_of(change: &Change, id: u64) -> Option<String> {
    let one = change.objects().iter().find(|one| one.id == id)?;
    let object = one.before.as_ref().or(one.after.as_ref())?.object.clone();
    let there = ObjectChange::new(id, None, Some(Placed { object, page: None }));
    on_paper(vec![there])?.object_name(id)
}

/// A document that holds nothing but `objects`.
fn on_paper(objects: Vec<ObjectChange>) -> Option<SchematicDocument> {
    let mut paper = Drawing::default();
    Change::of_objects(objects).apply(&mut paper).ok()?;
    Some(paper.document)
}

fn everything(document: &SchematicDocument) -> Selection {
    Selection {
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
    }
}
