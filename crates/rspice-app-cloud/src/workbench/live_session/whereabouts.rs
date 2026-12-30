//! What this person is at, as the others in a live session see it, and what the
//! others are at, in words.

use std::collections::HashSet;

use rspice_cloud_live::{Activity, Point, View};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::selection::Selection;

use super::{OpenProject, documents, sheets};
use crate::state::{CellViewRef, SheetId};
use crate::workbench::app_state::Model;

impl OpenProject<'_> {
    /// The drawing on this person's screen, as the session names it.
    pub(super) fn sheet_on_screen(&self) -> Option<String> {
        sheets::in_front(self.model)
            .filter(|_| self.shows_design())
            .map(|view| documents::sheet_name(&view))
    }

    /// What this person does with `document`, the drawing in front, or what
    /// they look at instead of one.
    pub(super) fn activity(&self, document: Option<&str>) -> Activity {
        let selection = document.map(|_| &self.model.schematic.session.editor.selection);
        let mut selected: Vec<u64> = (selection.into_iter())
            .flat_map(|selection| {
                (selection.components.iter())
                    .chain(&selection.wires)
                    .chain(selection.wire_segments.iter().map(|part| &part.wire_id))
                    .chain(selection.wire_vertices.iter().map(|part| &part.wire_id))
                    .chain(&selection.buses)
                    .chain(&selection.bus_taps)
                    .chain(&selection.net_labels)
                    .chain(&selection.design_notes)
                    .chain(&selection.documentation_shapes)
                    .chain(&selection.probes)
            })
            .copied()
            .collect();
        selected.sort_unstable();
        selected.dedup();
        let page = (self.on_screen.as_ref()).filter(|_| document.is_none());
        let result = page.and_then(|page| page.run.as_ref());
        Activity {
            looks_at: document
                .map(str::to_owned)
                .or_else(|| result.map(documents::result_name)),
            detail: page.and_then(|page| page.says.clone()),
            selected,
            holds: document.map_or_else(Vec::new, |_| self.holds.clone()),
            window: (self.on_screen.as_ref()).and_then(|page| page.window.clone()),
        }
    }

    /// Where the pointer is, on `document` or elsewhere, and which part of the
    /// page is on screen.
    pub(super) fn place(&self, document: Option<&str>) -> (Option<Point>, Option<View>) {
        let page = document
            .and_then(documents::sheet_of)
            .map(|view| page_name(view, self.model.active_sheet_id()));
        #[allow(clippy::cast_possible_truncation, reason = "a pixel more or less")]
        let on_drawing = page
            .zip(self.design.canvas_hover())
            .map(|(document, (x, y))| Point {
                document,
                x: x as f32,
                y: y as f32,
                presses: 0,
            });
        let Some(shown) = &self.on_screen else {
            return (on_drawing, None);
        };
        let pointer = (on_drawing.or_else(|| shown.pointer.clone())).map(|at| Point {
            presses: shown.presses,
            ..at
        });
        (pointer, Some(shown.view.clone()))
    }
}

/// These objects of `drawing`, selected.
#[must_use]
pub fn selection_of(drawing: &SchematicDocument, objects: &[u64]) -> Selection {
    let objects: HashSet<u64> = objects.iter().copied().collect();
    let of = |all: &mut dyn Iterator<Item = u64>| all.filter(|id| objects.contains(id)).collect();
    Selection {
        components: of(&mut drawing.components.iter().map(|part| part.id)),
        wires: of(&mut drawing.wires.iter().map(|wire| wire.id)),
        buses: of(&mut drawing.buses.iter().map(|bus| bus.id)),
        bus_taps: of(&mut drawing.bus_taps.iter().map(|tap| tap.id)),
        net_labels: of(&mut drawing.net_labels.iter().map(|label| label.id)),
        design_notes: of(&mut drawing.design_notes.iter().map(|note| note.id)),
        documentation_shapes: of(&mut drawing.documentation_shapes.iter().map(|shape| shape.id)),
        probes: of(&mut drawing.probes.iter().map(|probe| probe.id)),
        ..Selection::default()
    }
}

/// The name of one page of the drawing under the key `view`.
pub(super) fn page_name(view: &str, page: Option<SheetId>) -> String {
    let sheet = documents::sheet_name(view);
    match page {
        Some(page) => format!("{sheet}#{page}"),
        None => sheet,
    }
}

/// What somebody is at: "top \u{b7} at XAFE". The objects have a name while the
/// project of the session `is_open` here.
pub(super) fn says(activity: &Activity, model: &Model, is_open: bool) -> Option<String> {
    let Some(view) = activity.looks_at.as_deref().and_then(documents::sheet_of) else {
        return activity.detail.clone();
    };
    let content = &model.workspace.content;
    let drawing = if !is_open {
        None
    } else if sheets::in_front(model).as_deref() == Some(view) {
        Some(model.schematic.document())
    } else {
        content
            .schematic_buffers
            .get(view)
            .map(|buffer| buffer.document())
    };
    let at = |does: &str, objects: &[u64]| Some(format!("{does} {}", names(drawing?, objects)?));
    let doing = at("editing", &activity.holds).or_else(|| at("at", &activity.selected));
    let sheet = documents::sheet_title(view);
    let doing = doing.unwrap_or_else(|| {
        CellViewRef::from_key(view).map_or_else(|| "schematic".to_owned(), |view| view.view)
    });
    Some(format!("{sheet} \u{b7} {doing}"))
}

/// The objects of a drawing in words: the first one by its name, and how many
/// more there are.
fn names(drawing: &SchematicDocument, objects: &[u64]) -> Option<String> {
    let is = |id: &u64| objects.contains(id);
    let parts = (drawing.components.iter())
        .filter(|part| is(&part.id))
        .map(|part| part.name.as_str());
    let labels = (drawing.net_labels.iter())
        .filter(|label| is(&label.id))
        .map(|label| label.name.as_str());
    let first = parts.chain(labels).find(|name| !name.is_empty());
    match (first, objects.len()) {
        (_, 0) => None,
        (Some(name), 1) => Some(name.to_owned()),
        (Some(name), all) => Some(format!("{name} and {} more", all - 1)),
        (None, 1) if drawing.wires.iter().any(|wire| is(&wire.id)) => Some("a wire".to_owned()),
        (None, 1) if drawing.buses.iter().any(|bus| is(&bus.id)) => Some("a bus".to_owned()),
        (None, 1) => Some("an object".to_owned()),
        (None, all) => Some(format!("{all} objects")),
    }
}
