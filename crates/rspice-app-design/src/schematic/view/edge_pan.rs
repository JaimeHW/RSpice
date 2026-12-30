//! The view pans by itself while a gesture carries something to the canvas
//! edge: a move, a stretch, a wire or bus route, a held drag, a selection
//! box, a floating paste, or the ghost of a part or label being placed.
//! Every reference editor does this; without it a part cannot be carried,
//! nor a box drawn, past what is on screen.

use super::parts::{CanvasFacts, CanvasParts};
use crate::state::Tool;
use egui::{Popup, Rect, Response, Ui};
use rspice_schematic_editor::view::navigation::apply_edge_pan;

/// Pan toward the edge the pointer rests near, if a gesture is carrying
/// something, and keep frames coming while it does.
pub(super) fn edge_pan(ui: &Ui, response: &Response, canvas: Rect, state: &mut CanvasParts<'_>) {
    if !state.model.preferences.canvas_navigation().edge_pan
        || !carrying(&state.facts())
        || state.application_modal_open()
        || Popup::is_any_open(ui.ctx())
    {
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
    if apply_edge_pan(
        &mut state.model.schematic.session.editor.pan,
        canvas,
        pointer,
        dt,
        held,
    ) {
        ui.ctx().request_repaint();
    }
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
