//! The view pans by itself while a gesture carries something to the canvas
//! edge: a move, a stretch, a wire or bus route, a held drag, a selection
//! box, a floating paste, or the ghost of a part or label being placed.
//! Every reference editor does this; without it a part cannot be carried,
//! nor a box drawn, past what is on screen.

use super::parts::{CanvasFacts, CanvasParts};
use super::sheet_visibility;
use crate::state::Tool;
use egui::{Event, Popup, Rect, Response, Ui};
use rspice_schematic_editor::view::navigation::{EDGE_PAN_BAND, apply_edge_pan, held_at_extent};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

/// Pan toward the edge the pointer was moved to, if a gesture is carrying
/// something, and keep frames coming while it stays there and there is more
/// of the sheet to show.
pub(super) fn edge_pan(
    ui: &Ui,
    response: &Response,
    canvas: Rect,
    symbols: &SchematicSymbolContext,
    state: &mut CanvasParts<'_>,
) {
    if !state.model.preferences.canvas_navigation().edge_pan
        || !carrying(&state.facts())
        || state.application_modal_open()
        || Popup::is_any_open(ui.ctx())
    {
        note_moved_here(ui, None);
        return;
    }
    let (pointer, down) = ui.input(|input| {
        let pointer = &input.pointer;
        (pointer.latest_pos(), pointer.primary_down())
    });
    let Some(pointer) = pointer else {
        return;
    };
    // Another button let go beside a drag ends egui's hold, not the drag's.
    let held = response.is_pointer_button_down_on()
        || (down
            && (state.facts().schematic_drag_in_progress()
                || (state.model.schematic.session.editor.selection_rect).is_active()));
    let dt = ui.input(|input| input.stable_dt);
    let moved_here = note_moved_here(ui, Some(canvas.shrink(EDGE_PAN_BAND).contains(pointer)));
    if !held && !moved_here {
        return;
    }
    let editor = &state.model.schematic.session.editor;
    let (from, zoom) = (editor.pan, editor.zoom);
    let mut to = from;
    if !apply_edge_pan(&mut to, canvas, pointer, dt, held) {
        return;
    }
    let size = (f64::from(canvas.width()), f64::from(canvas.height()));
    let paper = state.model.active_drawing_sheet().geometry.paper.as_tuple();
    let mut stop = held_at_extent(from, to, paper, zoom, size);
    // What is drawn may reach past the paper; it is only looked for there.
    if stop != to
        && let Some((left, top, right, bottom)) = symbols
            .sheet_content_bounds(state.model.schematic.document(), |id| {
                sheet_visibility::object_is_on_active_sheet(&*state.model, id)
            })
    {
        let extent = (
            paper.0.min(f64::from(left)),
            paper.1.min(f64::from(top)),
            paper.2.max(f64::from(right)),
            paper.3.max(f64::from(bottom)),
        );
        stop = held_at_extent(from, to, extent, zoom, size);
    }
    if stop != from {
        state.model.schematic.session.editor.pan = stop;
        ui.ctx().request_repaint();
    }
}

/// Whether the pointer was moved to where it is from inside the canvas since
/// the last click or key: one a closing box or a click left at the edge asks
/// for nothing. `inside` is whether it is clear of the edge now, and `None`
/// while there is nothing to pan for.
fn note_moved_here(ui: &Ui, inside: Option<bool>) -> bool {
    let id = egui::Id::new("rspice.schematic.edge-pan");
    let pressed = ui.input(|input| {
        input.events.iter().any(|event| {
            matches!(
                event,
                Event::Key { pressed: true, .. }
                    | Event::Text(_)
                    | Event::PointerButton { pressed: true, .. }
            )
        })
    });
    ui.data_mut(|data| {
        let moved_here = data.get_temp_mut_or(id, false);
        *moved_here = match inside {
            Some(inside) => inside || (*moved_here && !pressed),
            None => false,
        };
        *moved_here
    })
}

/// Whether a gesture is carrying something across the canvas.
fn carrying(state: &CanvasFacts<'_>) -> bool {
    let editor = &state.model.schematic.session.editor;
    let move_draft = &state.design.move_selection;
    let stretch_draft = &state.design.stretch_selection;
    state.design.floating_paste.is_some()
        || state.schematic_drag_in_progress()
        || editor.wire_drawing.active
        || editor.bus_drawing.active
        || editor.selection_rect.is_active()
        || matches!(
            editor.tool,
            Tool::Place(_) | Tool::Label | Tool::OffSheetConnector
        )
        || (move_draft.armed && move_draft.canvas.anchor.is_some())
        || (stretch_draft.armed && stretch_draft.canvas.gesture.anchor.is_some())
}
