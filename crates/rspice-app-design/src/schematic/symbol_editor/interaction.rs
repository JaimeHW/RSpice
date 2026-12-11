//! App validation, undo and publication for symbol canvas requests.

use crate::schematic::view::CanvasParts;
use crate::state::Point;
use crate::state::{SymbolDocument, SymbolEditorMetadata};
use crate::ui::widgets::{CanvasEntry, CanvasEntryChoice};
use crate::workbench::app::actions::{
    apply_symbol_edit_request, symbol_pin_name_request, symbol_text_request,
};
use crate::workbench::app::load_active_symbol_editor_metadata;
use rspice_schematic_editor::symbol_editor::SymbolViewport;
use rspice_schematic_editor::symbol_editor::commands::SymbolTransform;
use rspice_schematic_editor::symbol_editor::commands::pin_name_refusal;
use rspice_schematic_editor::symbol_editor::interaction::{
    SymbolCanvasInput, SymbolCanvasRequest, SymbolEditCapabilities, bind_canvas_source,
    canvas_request, carry_step, edit_canvas, track_handle, track_pointer, turn_pin_tool_side,
};
use rspice_schematic_editor::symbol_editor::session::{SymbolEditorSession, SymbolTool};

pub fn bind_active_canvas(state: &mut CanvasParts<'_>) {
    let source = state.symbol_editor_request_source();
    bind_canvas_source(&mut state.design.symbol.editor, source);
}

pub(super) fn handle_canvas(
    state: &mut CanvasParts<'_>,
    document: &mut SymbolDocument,
    metadata: &mut SymbolEditorMetadata,
    viewport: SymbolViewport,
    response: &egui::Response,
) {
    let center = viewport.screen_to_world(viewport.rect.center());
    state.design.canvas_view_center = Some((center.x as f64, center.y as f64));
    state.design.canvas_hover = response.hover_pos().map(|position| {
        let point = viewport.screen_to_world(position);
        (point.x as f64, point.y as f64)
    });
    track_pointer(
        &mut state.design.symbol.editor,
        viewport,
        response.hover_pos(),
    );
    track_handle(
        &mut state.design.symbol.editor,
        document,
        viewport,
        response.hover_pos(),
    );
    if let Some(source) = &state.design.symbol.editor.canvas_source
        && let Some(request) =
            canvas_request(source, &state.design.symbol.editor, viewport, response)
        && apply_canvas_request(state, document, metadata, request)
    {
        begin_touch_pan(state, &response.ctx);
    }
}

/// A finger's drag that picked nothing up pans the view, as a schematic's
/// does: the camera catches up with the travel the finger made before the
/// drag was recognised, and the navigation pass follows it from here until
/// it lifts.
fn begin_touch_pan(state: &mut CanvasParts<'_>, ctx: &egui::Context) {
    rspice_schematic_editor::view::selection_drag::set_touch_pan(ctx, true);
    let Some(travel) =
        ctx.input(|input| Some(input.pointer.interact_pos()? - input.pointer.press_origin()?))
    else {
        return;
    };
    match state.symbol_in_place_mut() {
        Some(session) => {
            session.pan.0 += f64::from(travel.x);
            session.pan.1 += f64::from(travel.y);
        }
        None => {
            let editor = &mut state.design.symbol.editor;
            editor.pan.0 += travel.x;
            editor.pan.1 += travel.y;
        }
    }
}

/// The entry the text tool opens where it was clicked. What is typed shows
/// on the canvas as it will stand; Enter places it as one edit, and so does
/// a click elsewhere, as Virtuoso's and Altium's text tools keep what was
/// typed. Escape alone lets it go with nothing placed.
pub(super) fn show_text_entry(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    viewport: SymbolViewport,
) {
    let Some(draft) = state.design.symbol.editor.text_draft.as_mut() else {
        return;
    };
    let field = egui::Id::new("symbol-editor.text-entry");
    let anchor = viewport.world_to_screen(draft.anchor);
    // The canvas takes the keyboard on the click that opened the entry; the
    // entry takes it back once, so the reader can type at once.
    let take_caret = !std::mem::replace(&mut draft.caret_placed, true);
    let refusal = text_refusal(&draft.text);
    let escaped = ctx.input(|input| input.key_pressed(egui::Key::Escape));
    let choice = CanvasEntry::new("symbol-text", "Text", anchor)
        .commit_enabled(refusal.is_none() && !draft.text.trim().is_empty())
        .status(refusal.map_or(Ok(None), Err))
        .show(ctx, |rows| {
            rows.text("Text", field, &mut draft.text, "");
            Some(field)
        });
    if take_caret {
        ctx.memory_mut(|memory| memory.request_focus(field));
    }
    let typed = text_refusal(&draft.text).is_none() && !draft.text.trim().is_empty();
    let place = match choice {
        CanvasEntryChoice::None => return,
        CanvasEntryChoice::Commit => true,
        CanvasEntryChoice::Cancelled => typed && !escaped,
    };
    if !place {
        state.design.symbol.editor.text_draft = None;
    } else if let Some(request) =
        symbol_text_request(&mut state.design.symbol, state.model, state.workbench)
    {
        let modal_open = state.application_modal_open();
        apply_symbol_edit_request(
            &mut state.design.symbol,
            state.model,
            state.workbench,
            modal_open,
            request,
        );
    }
    crate::workbench::app_state::request_engineering_canvas_focus(ctx);
}

/// The name entry the Pin tool opens at the pin it has just placed. The
/// pin is in `document` under the name it was offered, which the entry
/// holds selected so typing replaces it; Enter keeps what was typed, and
/// Escape or a click elsewhere keeps the name the pin has.
pub(super) fn show_pin_name_entry(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    viewport: SymbolViewport,
    document: &SymbolDocument,
) {
    let Some(draft) = state.design.symbol.editor.pin_name_draft.as_mut() else {
        return;
    };
    let Some(tip) = document.pin(&draft.pin).and_then(|pin| pin.position) else {
        state.design.symbol.editor.pin_name_draft = None;
        return;
    };
    let field = egui::Id::new("symbol-editor.pin-name-entry");
    let take_caret = !std::mem::replace(&mut draft.caret_placed, true);
    let refusal = (draft.text != draft.pin)
        .then(|| pin_name_refusal(document, &draft.pin, &draft.text))
        .flatten();
    let choice = CanvasEntry::new("symbol-pin-name", "Pin", viewport.world_to_screen(tip))
        .commit_enabled(refusal.is_none())
        .status(refusal.map_or(Ok(None), Err))
        .show(ctx, |rows| {
            rows.text("Name", field, &mut draft.text, "");
            Some(field)
        });
    if take_caret {
        ctx.memory_mut(|memory| memory.request_focus(field));
        let mut edit = egui::text_edit::TextEditState::load(ctx, field).unwrap_or_default();
        edit.cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(draft.text.chars().count()),
            )));
        edit.store(ctx, field);
    }
    match choice {
        CanvasEntryChoice::Commit => {
            if let Some(request) =
                symbol_pin_name_request(&mut state.design.symbol, state.model, state.workbench)
            {
                let modal_open = state.application_modal_open();
                apply_symbol_edit_request(
                    &mut state.design.symbol,
                    state.model,
                    state.workbench,
                    modal_open,
                    request,
                );
            }
            crate::workbench::app_state::request_engineering_canvas_focus(ctx);
        }
        CanvasEntryChoice::Cancelled => {
            state.design.symbol.editor.pin_name_draft = None;
            crate::workbench::app_state::request_engineering_canvas_focus(ctx);
        }
        CanvasEntryChoice::None => {}
    }
}

/// The keys the symbol in front takes before any shortcut sees them, while
/// the canvas holds the keyboard, or holds the pointer with no field holding
/// it. R turns the pin the Pin tool is about to place. While something is
/// dragged or carried, R turns it and M flips it, inside the gesture's one
/// edit, so neither arms Draw rectangle or Move mid-gesture. While the
/// selection is carried, the arrow keys step it by the grid and Enter puts
/// it down.
pub(crate) fn symbol_keys_before_shortcuts(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    canvas_has_focus: bool,
) -> bool {
    if state.model.workspace.content.active_view_type() != Some(crate::state::ViewType::Symbol) {
        return false;
    }
    let editor = &state.design.symbol.editor;
    let over_canvas = editor.pointer.is_some() && ctx.memory(|memory| memory.focused().is_none());
    if !(canvas_has_focus || over_canvas) {
        return false;
    }
    let carried = editor.carry.is_some();
    let held = carried || editor.drag_live();
    let placing = editor.tool == SymbolTool::PlacePin && editor.pin_name_draft.is_none();
    let mut input = SymbolCanvasInput::default();
    if held {
        input.turn = ctx.input_mut(|keys| {
            if keys.consume_key(egui::Modifiers::NONE, egui::Key::R) {
                Some(SymbolTransform::Rotate)
            } else if keys.consume_key(egui::Modifiers::NONE, egui::Key::M) {
                Some(SymbolTransform::MirrorHorizontal)
            } else {
                None
            }
        });
    } else if placing && ctx.input_mut(|keys| keys.consume_key(egui::Modifiers::NONE, egui::Key::R))
    {
        if let Ok(document) = state.model.load_active_symbol_document() {
            let pointer = state.design.symbol.editor.pointer;
            turn_pin_tool_side(&mut state.design.symbol.editor, &document, pointer);
        }
        ctx.request_repaint();
        return true;
    }
    if carried && canvas_has_focus {
        let step = carry_step(&state.design.symbol.editor);
        ctx.input_mut(|keys| {
            for (key, x, y) in [
                (egui::Key::ArrowLeft, -step, 0),
                (egui::Key::ArrowRight, step, 0),
                (egui::Key::ArrowUp, 0, -step),
                (egui::Key::ArrowDown, 0, step),
            ] {
                if keys.consume_key(egui::Modifiers::NONE, key) {
                    input.nudge = input.nudge + Point::new(x, y);
                }
            }
            input.put_down = keys.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
        });
    }
    if input.turn.is_none() && input.nudge == Point::origin() && !input.put_down {
        return false;
    }
    apply_held_keys(state, input);
    ctx.request_repaint();
    true
}

/// While Move or a copy carries the selection the arrow keys step it, so
/// the canvas keeps them rather than letting egui pass the keyboard to the
/// next widget, which took Enter with it. With nothing carried they are left
/// to egui, as on every canvas.
pub(super) fn hold_arrows_while_carrying(response: &egui::Response, session: &SymbolEditorSession) {
    if session.carry.is_some() && response.has_focus() {
        response.ctx.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    escape: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
    }
}

/// Apply keys to what is dragged or carried. They read no pointer: a turn
/// keeps the pivot, and a step moves by the grid.
fn apply_held_keys(state: &mut CanvasParts<'_>, input: SymbolCanvasInput) {
    let Ok(mut document) = state.model.load_active_symbol_document() else {
        return;
    };
    let Ok(mut metadata) = load_active_symbol_editor_metadata(state.model, &document) else {
        return;
    };
    let editor = &state.design.symbol.editor;
    let request = SymbolCanvasRequest {
        source: state.symbol_editor_request_source(),
        tool: editor.tool,
        selection: editor.effective_selection(),
        viewport: SymbolViewport::new(egui::Rect::NOTHING, 1.0, egui::Vec2::ZERO),
        input: SymbolCanvasInput {
            // Inside a drag the keys are part of it: its parents' wiring
            // stays held until the pointer lets go.
            dragged: state.design.symbol.editor.drag_live(),
            ..input
        },
    };
    apply_canvas_request(state, &mut document, &mut metadata, request);
}

/// Why `text` cannot be placed as typed, if it cannot.
fn text_refusal(text: &str) -> Option<&'static str> {
    text.chars()
        .any(char::is_control)
        .then_some("Text cannot hold control characters.")
}

/// Apply `request` to the symbol in front; whether it began a finger's pan.
pub fn apply_canvas_request(
    state: &mut CanvasParts<'_>,
    document: &mut SymbolDocument,
    metadata: &mut SymbolEditorMetadata,
    request: SymbolCanvasRequest,
) -> bool {
    if request.source != state.symbol_editor_request_source()
        || state.design.symbol.editor.canvas_source.as_ref() != Some(&request.source)
        || request.tool != state.design.symbol.editor.tool
        || request.selection != state.design.symbol.editor.effective_selection()
        || state.application_modal_open()
    {
        return false;
    }
    let capabilities = SymbolEditCapabilities {
        edit: !state.schematic_edit_read_only(),
    };
    let outcome = edit_canvas(
        &mut state.design.symbol.editor,
        document,
        metadata,
        request.viewport,
        request.input,
        capabilities,
    );
    if outcome.edit_denied {
        state.deny_read_only_edit();
    }
    // A tool's refusal depends on where it was used: it is said beside the
    // pointer as well as on the status line.
    if let Some(refusal) = outcome.refusal {
        state.refuse_at_pointer(refusal);
    }
    if let Some(before) = outcome.undo_before {
        // A new gesture: whatever an earlier one held open is over.
        state.finish_symbol_parent_edit();
        state.record_symbol_edit(&before, &outcome.step);
    }
    if outcome.changed {
        if let Err(error) = state.store_symbol_canvas_frame(document, metadata) {
            state.model.report_failure("Symbol edit not kept", error);
        } else {
            // Advancing our own revision keeps every event of this drag on one undo entry.
            state.design.symbol.editor.canvas_source = Some(state.symbol_editor_request_source());
        }
    }
    // A drag or a carry reaches the parent schematics as one edit, closed
    // when it ends; a click is an edit of its own.
    if (!request.input.dragged || request.input.drag_stopped)
        && state.design.symbol.editor.carry.is_none()
    {
        state.finish_symbol_parent_edit();
    }
    outcome.pan
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
