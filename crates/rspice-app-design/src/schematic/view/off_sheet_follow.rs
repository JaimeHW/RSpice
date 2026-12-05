//! Following an off-sheet connector to its partner on another sheet: a click
//! on the reference the canvas letters after its tab, or on a page in the
//! inspector's Partners row, brings that partner forward, as a click on an
//! intersheet reference does in KiCad.

use crate::state::{Point, SheetId};
use crate::workbench::app::actions::workspace::NavigationParts;
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::ShowOnSchematic;
use rspice_design::schematic::selection::Selection;
use rspice_schematic_editor::view::net_labels::{partner_reference_at, partner_reference_rect};
use rspice_schematic_editor::view::viewport::Viewport;

use super::parts::CanvasParts;

/// Bring `connector`, standing at `at` on `sheet` of the open drawing,
/// forward: its sheet in front, it alone selected, the canvas centred on it.
pub(crate) fn show_partner(
    mut navigation: NavigationParts<'_>,
    sheet: SheetId,
    connector: u64,
    at: Point,
) -> bool {
    let cell_view = navigation
        .model
        .workspace
        .content
        .active_schematic_reference();
    let mut selection = Selection::default();
    selection.select_net_label(connector);
    navigation.show_on_schematic(ShowOnSchematic {
        cell_view,
        sheet: Some(sheet),
        point: at,
        selection,
    })
}

/// Follow the off-sheet connector whose lettered reference stands under
/// `pointer` to the partner at the place clicked. Returns whether the
/// pointer was on a reference.
pub(super) fn follow_partner_reference(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    pointer: egui::Pos2,
) -> bool {
    let places = state.model.off_sheet_partner_places();
    let target = state
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .find_map(|label| {
            let places = places.get(&label.id)?;
            let lettered = places
                .iter()
                .map(|place| place.reference())
                .collect::<Vec<_>>()
                .join(", ");
            let index =
                partner_reference_at(ctx, viewport, label, &format!("[{lettered}]"), pointer)?;
            places.get(index).cloned()
        });
    let Some(place) = target else {
        return false;
    };
    let navigation = state
        .design
        .navigation_parts(state.model, state.workbench, state.runs);
    show_partner(navigation, place.sheet, place.connector, place.at);
    true
}

/// Whether `pointer` rests on the reference lettered after an off-sheet
/// connector's tab, where a click follows to the partner and the cursor is
/// a hand, as over an intersheet reference in KiCad.
pub(super) fn on_partner_reference(
    ctx: &egui::Context,
    model: &Model,
    viewport: &Viewport,
    pointer: egui::Pos2,
) -> bool {
    let references = super::scene::off_sheet_references(ctx, model);
    if references.is_empty() {
        return false;
    }
    model.schematic.document().net_labels.iter().any(|label| {
        references.get(&label.id).is_some_and(|lettered| {
            partner_reference_rect(ctx, viewport, label, lettered)
                .is_some_and(|rect| rect.contains(pointer))
        })
    })
}
