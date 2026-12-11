//! The canvas half of a floating Paste or Duplicate: the copy follows the
//! pointer, the arrow keys nudge it, a click or Enter places it, and the
//! armed Move's preview draws what the placement would leave.

use super::super::symbols::SymbolLibrary;
use super::preview::{preview_view, transform_preview_style};
use super::sheet_visibility::{
    off_active_sheet, pasted_labels, settle_pasted_labels_on_active_sheet,
    with_active_wire_topology_in,
};
use super::snap_resolution::resolve_grid_pointer;
use super::{SchematicSymbolContext, parts::CanvasParts, viewport::Viewport};
use crate::state::Point;
use crate::workbench::app::{cancel_floating_paste_in, floating_paste_scope, on_grid};
use egui::{Key, Modifiers, Painter, PointerButton, Response, Ui};
use rspice_schematic_editor::view::preview;

/// Carry the floating copy with the pointer and place it on a click.
/// Returns whether a copy was floating, in which case it owned the frame's
/// canvas input.
pub(super) fn handle_floating_paste(
    ui: &Ui,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
) -> bool {
    if state.design.floating_paste.is_none() {
        return false;
    }
    if state.application_modal_open() {
        return true;
    }
    // The drawing changed under the floating copy, which stops; a notice
    // says why.
    if let Err(notice) = floating_paste_scope(&state.design.floating_paste, state.model) {
        let verb = state
            .design
            .floating_paste
            .as_ref()
            .map_or("Paste", |floating| floating.origin.verb());
        cancel_floating_paste_in(&mut state.design.floating_paste, state.workbench);
        state
            .model
            .report_warning(format!("{verb} cancelled"), notice);
        return true;
    }
    let grid = state.model.schematic.document().grid_size;
    let on_canvas = |position| {
        on_grid(
            resolve_grid_pointer(state.model, viewport, position).snapped_position,
            grid,
        )
    };
    let clicked = response
        .clicked_by(PointerButton::Primary)
        .then(|| response.interact_pointer_pos())
        .flatten()
        .map(on_canvas);
    let hovered = response.hover_pos().map(on_canvas);
    let keyboard = (response.has_focus() || response.contains_pointer())
        .then(|| ui.input_mut(|input| consume_keyboard(input, grid)));
    let Some(floating) = state.design.floating_paste.as_mut() else {
        return true;
    };
    if let Some(pointer) = clicked.or(hovered) {
        floating.follow(pointer);
    }
    let (step, enter) = keyboard.unwrap_or((Point::origin(), false));
    if step != Point::origin() {
        floating.nudge(step);
    }
    if clicked.is_some() || enter {
        response.request_focus();
        state.place_floating_paste();
    }
    true
}

/// The arrow keys' grid step and whether Enter was pressed.
fn consume_keyboard(input: &mut egui::InputState, grid: i32) -> (Point, bool) {
    let mut step = Point::origin();
    for (key, x, y) in [
        (Key::ArrowLeft, -grid, 0),
        (Key::ArrowRight, grid, 0),
        (Key::ArrowUp, 0, -grid),
        (Key::ArrowDown, 0, grid),
    ] {
        if input.consume_key(Modifiers::NONE, key) {
            step = step + Point::new(x, y);
        }
    }
    (step, input.consume_key(Modifiers::NONE, Key::Enter))
}

/// Draw the floating copy where the click would land it, joined to the
/// wiring under it, through the armed Move's candidate painter.
pub(super) fn draw_floating_paste_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
    symbol_library: Option<&SymbolLibrary>,
) {
    let content_version = state.model.schematic.content_version();
    let Some(floating) = state.design.floating_paste.as_ref() else {
        return;
    };
    if floating.current_preview(content_version).is_none() {
        let at = floating.at();
        let mut candidate = state.model.schematic.clone();
        let labels_before = candidate.document().net_labels.len();
        let result = candidate.paste_at_checked(
            &floating.objects,
            at,
            off_active_sheet(&state.model.workspace),
        );
        if matches!(result, Ok(true)) {
            let laid = pasted_labels(&floating.objects, &candidate, labels_before);
            with_active_wire_topology_in(
                &state.model.workspace,
                &mut candidate,
                |candidate, scope| {
                    candidate.connect_pasted_selection(
                        |component| symbol_context.terminal_points(component),
                        scope,
                    );
                },
            );
            // The copy's labels float reading the way the click will land
            // them.
            candidate.follow_net_labels_from(
                state.model.schematic.document(),
                off_active_sheet(&state.model.workspace),
                |part| symbol_context.resolved_symbol(part),
            );
            settle_pasted_labels_on_active_sheet(
                &state.model.workspace,
                &mut candidate,
                &floating.copied,
                &laid,
                symbol_context,
            );
        }
        let diff = preview::TransformCandidateDiff::between(
            state.model.schematic.document(),
            candidate.document(),
        );
        if let Some(floating) = state.design.floating_paste.as_mut() {
            floating.remember_preview(content_version, diff, result);
        }
    }
    let Some(floating) = state.design.floating_paste.as_ref() else {
        return;
    };
    let Some(preview_state) = floating.current_preview(content_version) else {
        return;
    };
    let at = floating.at();
    let (valid, detail) = match &preview_state.result {
        Ok(true) => (
            true,
            match floating.objects.count() {
                1 => format!("{}, {} \u{b7} 1 object", at.x, at.y),
                count => format!("{}, {} \u{b7} {count} objects", at.x, at.y),
            },
        ),
        Ok(false) => return,
        Err(error) => (false, error.clone()),
    };
    if valid {
        preview::draw_move_diff(
            painter,
            viewport,
            &preview_view(state.model),
            &preview_state.diff,
            &transform_preview_style(state.design, symbol_context, symbol_library),
            || state.model.sheet_text_variables(),
        );
    }
    preview::draw_transform_feedback(painter, response, valid, detail);
}
