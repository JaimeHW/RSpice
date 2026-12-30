//! App authority, history and publication for symbol editor commands.

use crate::state::Point;
use crate::workbench::app::actions::pasting::offer_copy;
use crate::workbench::app::actions::workspace::deny_read_only_edit;
use crate::workbench::app::actions::workspace::symbol_document::{
    SymbolUiState, active_symbol_ports, finish_symbol_parent_edit,
    load_active_symbol_editor_metadata, record_symbol_edit, store_active_symbol_document,
    store_active_symbol_editor_bundle, store_symbol_canvas_frame, symbol_editor_request_source,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;
use rspice_schematic_editor::symbol_editor::commands::{self, SymbolEditAction, SymbolEditRequest};
use rspice_schematic_editor::symbol_editor::interaction::{
    SymbolEditCapabilities, bind_canvas_source,
};
use rspice_schematic_editor::symbol_editor::session::{
    SymbolCarry, SymbolCarryKind, SymbolClipboard, SymbolSelection, SymbolTool,
};

/// The request that places the text typed into the text tool's entry, once
/// the canvas is bound to the document in front; `None` with no draft, or on
/// a read-only symbol, which lets the draft go.
pub fn symbol_text_request(
    symbol: &mut SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
) -> Option<SymbolEditRequest> {
    // A key can arrive after navigation and before the new canvas has rendered.
    let source = symbol_editor_request_source(model, wb);
    bind_canvas_source(&mut symbol.editor, source);
    let draft = symbol.editor.text_draft.clone()?;
    if deny_read_only_edit(model, wb) {
        symbol.editor.text_draft = None;
        return None;
    }
    Some(symbol_edit_request(
        symbol,
        model,
        wb,
        SymbolEditAction::PlaceText {
            anchor: draft.anchor,
            text: draft.text,
        },
    ))
}

/// Arm `tool` on the symbol canvas. A pin starts from the document in front
/// and the ports its interface declares, so the tool offers the next pin it
/// would place.
pub fn activate_symbol_tool(symbol: &mut SymbolUiState, model: &Model, tool: SymbolTool) {
    let pin_tool = tool == SymbolTool::PlacePin;
    let document = pin_tool
        .then(|| model.load_active_symbol_document().ok())
        .flatten();
    let ports = if pin_tool {
        active_symbol_ports(model)
    } else {
        Vec::new()
    };
    commands::activate_tool(&mut symbol.editor, tool, document.as_ref(), &ports);
}

/// The request that names the pin the Pin tool has just placed what was
/// typed into its entry; `None` with no entry open, or on a read-only
/// symbol, which lets the entry go.
pub fn symbol_pin_name_request(
    symbol: &mut SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
) -> Option<SymbolEditRequest> {
    let source = symbol_editor_request_source(model, wb);
    bind_canvas_source(&mut symbol.editor, source);
    let draft = symbol.editor.pin_name_draft.clone()?;
    if deny_read_only_edit(model, wb) {
        symbol.editor.pin_name_draft = None;
        return None;
    }
    Some(symbol_edit_request(
        symbol,
        model,
        wb,
        SymbolEditAction::RenamePlacedPin {
            pin: draft.pin,
            name: draft.text.trim().to_owned(),
        },
    ))
}

/// Turn, flip, line up, space out or snap to the grid the selected pins,
/// shapes and labels as one edit. `modal_open` is whether anything holding
/// the application modal is open, which refuses the edit.
pub fn edit_selected_symbol_items(
    symbol: &mut SymbolUiState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    modal_open: bool,
    action: SymbolEditAction,
) {
    if symbol.editor.effective_selection().is_empty() || deny_read_only_edit(model, wb) {
        return;
    }
    let request = symbol_edit_request(symbol, model, wb, action);
    apply_symbol_edit_request(symbol, model, wb, modal_open, request);
}

pub fn select_all_symbol_items(
    symbol: &mut SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
) {
    let document = match model.load_active_symbol_document() {
        Ok(document) => document,
        Err(error) => {
            wb.prompt_warning(error);
            return;
        }
    };
    symbol
        .editor
        .set_selection(SymbolSelection::all_in(&document));
}

pub fn copy_selected_symbol_shape(
    symbol: &mut SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
) {
    if let Some(clipboard) = selected_symbol_items(symbol, model, wb) {
        offer_copy(clipboard.to_text(), wb);
        symbol.editor.clipboard = clipboard;
    }
}

/// Paste the symbol editor's clipboard at the pointer, or at the middle of
/// the view: the copy floats on the pointer until a click places it, as a
/// schematic's paste does. `modal_open` is whether anything holding the
/// application modal is open, which refuses the edit.
pub fn paste_symbol_shape(
    symbol: &mut SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
    canvas_hover: Option<(f64, f64)>,
    canvas_view_center: Option<(f64, f64)>,
    modal_open: bool,
) {
    let items = symbol.editor.clipboard.clone();
    let target = paste_target(canvas_hover, canvas_view_center);
    float_symbol_copy(
        symbol,
        model,
        wb,
        modal_open,
        items,
        target,
        SymbolCarryKind::Paste,
    );
}

/// Paste a copy of the selection, floating on the pointer until a click
/// places it; the user's clipboard is not touched.
pub fn duplicate_selected_symbol_shape(
    symbol: &mut SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
    canvas_hover: Option<(f64, f64)>,
    canvas_view_center: Option<(f64, f64)>,
    modal_open: bool,
) {
    if let Some(items) = selected_symbol_items(symbol, model, wb) {
        let target = paste_target(canvas_hover, canvas_view_center);
        float_symbol_copy(
            symbol,
            model,
            wb,
            modal_open,
            items,
            target,
            SymbolCarryKind::Duplicate,
        );
    }
}

/// Where a copy floats first: under the pointer, or at the middle of the
/// view when the pointer is off the canvas.
fn paste_target(canvas_hover: Option<(f64, f64)>, canvas_view_center: Option<(f64, f64)>) -> Point {
    canvas_hover
        .or(canvas_view_center)
        .map(|(x, y)| Point::new(x.round() as i32, y.round() as i32))
        .unwrap_or_else(|| Point::new(10, 10))
}

/// Float `items` on the pointer with their middle at `target`, snapped. The
/// symbol is not touched until a click or Enter puts the copy down, as one
/// step; Escape lets it go and leaves nothing. A tool armed, or anything
/// dragged or carried, stops first, as a new command stops the last.
fn float_symbol_copy(
    symbol: &mut SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
    modal_open: bool,
    items: SymbolClipboard,
    target: Point,
    kind: SymbolCarryKind,
) {
    if modal_open || items.is_empty() || deny_read_only_edit(model, wb) {
        return;
    }
    let editor = &mut symbol.editor;
    if editor.tool != SymbolTool::Select {
        commands::activate_tool(editor, SymbolTool::Select, None, &[]);
    }
    editor.clear_drag_state();
    editor.stretch = None;
    let at = commands::carry_snap(editor, !items.pins.is_empty(), target);
    editor.carry = Some(SymbolCarry::copy(kind, items, at));
}

/// Move: the selection follows the pointer from a click or a press on it
/// until a click puts it down, as a schematic's Move does.
pub fn arm_symbol_move(symbol: &mut SymbolUiState, model: &Model, wb: &mut WorkbenchSession) {
    if deny_read_only_edit(model, wb) {
        return;
    }
    if symbol.editor.effective_selection().is_empty() {
        wb.prompt_warning("Select what to move first.");
        return;
    }
    symbol.editor.clear_drag_state();
    symbol.editor.stretch = None;
    symbol.editor.carry = Some(SymbolCarry::moving());
}

/// Escape while something is dragged or carried: the symbol goes back to how
/// it stood when the gesture began, and the gesture leaves no undo step.
/// Whether there was a gesture to let go of.
pub fn cancel_symbol_gesture(
    symbol: &mut SymbolUiState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> bool {
    let editor = &mut symbol.editor;
    if !editor.drag_live() && editor.carry.is_none() {
        return false;
    }
    let recorded = editor.drag_undo_recorded;
    let before = editor.drag_before.take();
    editor.clear_drag_state();
    if recorded && let Some(before) = before {
        let (document, metadata) = *before;
        // Inside the edit the gesture held open, so its parents' wires go
        // back with the pins and no parent records a step either.
        match store_symbol_canvas_frame(symbol, model, wb, &document, &metadata) {
            Ok(()) => {
                symbol
                    .history
                    .pop_undo(&model.workspace.content.active_key());
            }
            Err(error) => model.report_failure("Symbol not restored", error),
        }
        symbol.editor.canvas_source = Some(symbol_editor_request_source(model, wb));
    }
    finish_symbol_parent_edit(symbol, model);
    true
}

/// The selected pins and shapes, as a clipboard would hold them.
fn selected_symbol_items(
    symbol: &SymbolUiState,
    model: &Model,
    wb: &mut WorkbenchSession,
) -> Option<SymbolClipboard> {
    let document = match model.load_active_symbol_document() {
        Ok(document) => document,
        Err(error) => {
            wb.prompt_warning(error);
            return None;
        }
    };
    let selection = symbol.editor.effective_selection();
    Some(commands::clipboard_from_selection(&document, &selection))
}

/// Delete the selected pins and shapes; `cut` copies them first.
pub fn delete_selected_symbol_item(
    symbol: &mut SymbolUiState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    modal_open: bool,
    cut: bool,
) {
    if symbol.editor.effective_selection().is_empty() || deny_read_only_edit(model, wb) {
        return;
    }
    let request = symbol_edit_request(symbol, model, wb, SymbolEditAction::Delete { cut });
    apply_symbol_edit_request(symbol, model, wb, modal_open, request);
}

pub fn symbol_edit_request(
    symbol: &SymbolUiState,
    model: &Model,
    wb: &WorkbenchSession,
    action: SymbolEditAction,
) -> SymbolEditRequest {
    SymbolEditRequest {
        source: symbol_editor_request_source(model, wb),
        selection: symbol.editor.effective_selection(),
        tool: symbol.editor.tool,
        action,
    }
}

/// Naming the pin the Pin tool has just placed is part of placing it, as a
/// pin is added in one step in KiCad and Virtuoso: the placement's undo step
/// takes the name, so one Undo takes the named pin away. Whether that step
/// was on top to take it.
fn fold_name_into_placement(
    symbol: &mut SymbolUiState,
    model: &Model,
    pin: &str,
    name: &str,
) -> bool {
    let key = model.workspace.content.active_key();
    if symbol.history.undo_step(&key) != Some(format!("Place pin {pin}").as_str()) {
        return false;
    }
    let Some(mut placed) = symbol.history.pop_undo(&key) else {
        return false;
    };
    placed.step = format!("Place pin {name}");
    symbol.history.record_edit(key, placed);
    true
}

/// Apply `request` while the source, selection and tool it was made against
/// still hold and nothing holds the application modal (`modal_open`).
pub fn apply_symbol_edit_request(
    symbol: &mut SymbolUiState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    modal_open: bool,
    request: SymbolEditRequest,
) {
    if request.source != symbol_editor_request_source(model, wb)
        || request.selection != symbol.editor.effective_selection()
        || request.tool != symbol.editor.tool
        || modal_open
    {
        return;
    }
    if let SymbolEditAction::PlaceText { anchor, .. } = &request.action
        && symbol.editor.text_draft.as_ref().map(|draft| draft.anchor) != Some(*anchor)
    {
        return;
    }
    if let SymbolEditAction::RenamePlacedPin { pin, .. } = &request.action
        && symbol
            .editor
            .pin_name_draft
            .as_ref()
            .map(|draft| &draft.pin)
            != Some(pin)
    {
        return;
    }
    if deny_read_only_edit(model, wb) {
        return;
    }
    let mut document = match model.load_active_symbol_document() {
        Ok(document) => document,
        Err(error) => {
            wb.prompt_warning(error);
            return;
        }
    };
    // Placing text stores only geometry. Do not materialize editor metadata.
    let mut metadata = if request.action.document_only() {
        None
    } else {
        match load_active_symbol_editor_metadata(model, &document) {
            Ok(metadata) => Some(metadata),
            Err(error) => {
                wb.prompt_warning(error);
                return;
            }
        }
    };
    let capabilities = SymbolEditCapabilities {
        edit: !model.schematic_edit_read_only(),
    };
    let cuts = matches!(request.action, SymbolEditAction::Delete { cut: true });
    let naming = match &request.action {
        SymbolEditAction::RenamePlacedPin { pin, name } => Some((pin.clone(), name.clone())),
        _ => None,
    };
    let outcome = commands::apply_edit(
        &mut symbol.editor,
        &mut document,
        metadata.as_mut(),
        request.action,
        capabilities,
    );
    if let Some(refusal) = outcome.refusal {
        wb.prompt_warning(refusal);
    }
    if let Some(before) = outcome.undo_before {
        let folded = naming
            .as_ref()
            .is_some_and(|(pin, name)| fold_name_into_placement(symbol, model, pin, name));
        if !folded {
            record_symbol_edit(symbol, model, &before, &outcome.step);
        }
    }
    if cuts && outcome.changed {
        offer_copy(symbol.editor.clipboard.to_text(), wb);
    }
    if outcome.changed {
        let stored = match metadata {
            Some(metadata) => {
                store_active_symbol_editor_bundle(symbol, model, wb, &document, &metadata)
            }
            None => store_active_symbol_document(symbol, model, &document),
        };
        match stored {
            Err(error) => model.report_failure("Symbol edit not kept", error),
            Ok(_) => {
                if let Some(report) = outcome.report {
                    wb.prompt(report);
                }
            }
        }
    }
}
