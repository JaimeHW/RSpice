//! Following an off-sheet connector to its partner on another sheet: a click
//! on the reference the canvas letters by its flag, or on a page in the
//! inspector's Partners row, brings that partner forward, as a click on an
//! intersheet reference does in KiCad.

use crate::state::{Point, SheetId};
use crate::workbench::app::actions::workspace::NavigationParts;
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::ShowOnSchematic;
use rspice_design::schematic::selection::Selection;
use rspice_schematic_editor::view::net_labels::{partner_reference_at, partner_reference_rect};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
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
    symbols: &SchematicSymbolContext,
    viewport: &Viewport,
    pointer: egui::Pos2,
) -> bool {
    let references = super::scene::off_sheet_references(ctx, state.model, symbols);
    let labels = &state.model.schematic.document().net_labels;
    let clicked = labels.iter().find_map(|label| {
        let reference = references.get(&label.id)?;
        let index = partner_reference_at(ctx, viewport, label, reference, pointer)?;
        Some((label.id, index))
    });
    let Some(place) = clicked.and_then(|(connector, index)| {
        let places = state.model.off_sheet_partner_places();
        places.get(&connector)?.get(index).cloned()
    }) else {
        return false;
    };
    let navigation = state
        .design
        .navigation_parts(state.model, state.workbench, state.runs);
    show_partner(navigation, place.sheet, place.connector, place.at);
    true
}

/// Whether `pointer` rests on the reference lettered by an off-sheet
/// connector's flag, where a click follows to the partner and the cursor is
/// a hand, as over an intersheet reference in KiCad.
pub(super) fn on_partner_reference(
    ctx: &egui::Context,
    model: &Model,
    symbols: &SchematicSymbolContext,
    viewport: &Viewport,
    pointer: egui::Pos2,
) -> bool {
    let references = super::scene::off_sheet_references(ctx, model, symbols);
    if references.is_empty() {
        return false;
    }
    model.schematic.document().net_labels.iter().any(|label| {
        references.get(&label.id).is_some_and(|reference| {
            partner_reference_rect(ctx, viewport, label, reference)
                .is_some_and(|rect| rect.contains(pointer))
        })
    })
}
