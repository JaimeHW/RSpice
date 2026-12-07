//! The symbol canvas's context menu: its rows, the keys they show and what
//! each one runs. It is drawn by the schematic canvas's own menu surface.
//!
//! Every row is a command the menus and keys run, under the same key, or a
//! key the shape being drawn answers to on the canvas. A right-click while a
//! shape is being drawn opens the drawing's rows and leaves the shape as it
//! was.

use egui::{Context, Response};
use rspice_schematic_editor::symbol_editor::SymbolViewport;
use rspice_schematic_editor::symbol_editor::arrange::selection_pivot;
use rspice_schematic_editor::symbol_editor::context_menu::{
    self as symbol_menu, SymbolMenuAction, SymbolMenuBinding, SymbolMenuTarget,
};
use rspice_schematic_editor::symbol_editor::interaction::{SymbolCanvasInput, SymbolCanvasRequest};
use rspice_schematic_editor::symbol_editor::session::{SymbolSelection, SymbolTool};
use rspice_schematic_editor::view::context_menu::{
    self as context_surface, ContextCommand, ContextEntry, ContextIcon, ContextMenuRequest,
    ContextMenuView,
};

use super::interaction::apply_canvas_request;
use crate::schematic::view::CanvasParts;
use crate::state::command_catalog::CommandKey;
use crate::state::{SymbolDocument, SymbolEditorMetadata};
use crate::workbench::app::actions::{duplicate_selected_symbol_shape, paste_symbol_shape};
use crate::workbench::design::commands::DesignCommand;
use crate::workbench::framework::command_registry::{WorkbenchCommand, ids};
use crate::workbench::framework::feature::Execute;

/// The key a row shows: its command's, as the menus show it, or the key the
/// shape being drawn answers to on the canvas.
#[derive(Debug, Clone, Copy)]
enum RowKey {
    Command(CommandKey),
    Canvas(egui::Key),
}

#[derive(Debug, Clone, Copy)]
struct Row {
    action: SymbolMenuAction,
    /// The glyph of the toolbar button that runs the same command; a row
    /// with no such button wears none, as the schematic's menu does, so no
    /// glyph stands for two actions.
    icon: Option<ContextIcon>,
    label: &'static str,
    key: RowKey,
}

const fn row(
    action: SymbolMenuAction,
    icon: ContextIcon,
    label: &'static str,
    key: CommandKey,
) -> ContextEntry<Row> {
    ContextEntry::Command(Row {
        action,
        icon: Some(icon),
        label,
        key: RowKey::Command(key),
    })
}

/// A row for a command with no toolbar button, which wears no glyph.
const fn bare_row(
    action: SymbolMenuAction,
    label: &'static str,
    key: CommandKey,
) -> ContextEntry<Row> {
    ContextEntry::Command(Row {
        action,
        icon: None,
        label,
        key: RowKey::Command(key),
    })
}

/// A selection's rows, in the schematic menu's order. The Inspector shows
/// whatever is selected, so there is no Properties row to open it.
const SELECTION_ROWS: &[ContextEntry<Row>] = &[
    row(
        SymbolMenuAction::Rotate,
        ContextIcon::Rotate,
        DesignCommand::RotateSelection.declared_spec().label,
        DesignCommand::RotateSelection.key(),
    ),
    row(
        SymbolMenuAction::Mirror,
        ContextIcon::Mirror,
        DesignCommand::MirrorSelectionHorizontal
            .declared_spec()
            .label,
        DesignCommand::MirrorSelectionHorizontal.key(),
    ),
    row(
        SymbolMenuAction::MirrorVertical,
        ContextIcon::MirrorVertical,
        DesignCommand::MirrorSelectionVertical.declared_spec().label,
        DesignCommand::MirrorSelectionVertical.key(),
    ),
    ContextEntry::Separator,
    // Not offered on Reference, Value or Model alone: the symbol has one of
    // each, so there is nothing to copy; see `menu_view`.
    bare_row(
        SymbolMenuAction::Cut,
        WorkbenchCommand::Cut.declared_spec().label,
        ids::CUT,
    ),
    bare_row(
        SymbolMenuAction::Copy,
        WorkbenchCommand::Copy.declared_spec().label,
        ids::COPY,
    ),
    row(
        SymbolMenuAction::Duplicate,
        ContextIcon::Duplicate,
        "Duplicate",
        ids::DUPLICATE,
    ),
    row(
        SymbolMenuAction::Delete,
        ContextIcon::Trash,
        "Delete",
        ids::DELETE,
    ),
];

/// The bare canvas's rows: what can be put down there, and the view.
const CANVAS_ROWS: &[ContextEntry<Row>] = &[
    // Where the menu was opened, which is the point a reader right-clicks
    // to say "here".
    bare_row(SymbolMenuAction::Paste, "Paste here", ids::PASTE),
    ContextEntry::Separator,
    row(
        SymbolMenuAction::Tool(SymbolTool::PlacePin),
        ContextIcon::SymbolPin,
        "Place pin",
        DesignCommand::SymbolPinTool.key(),
    ),
    row(
        SymbolMenuAction::Tool(SymbolTool::Line),
        ContextIcon::Line,
        "Draw line",
        DesignCommand::SymbolPolylineTool.key(),
    ),
    row(
        SymbolMenuAction::Tool(SymbolTool::Rectangle),
        ContextIcon::Rectangle,
        "Draw rectangle",
        DesignCommand::SymbolRectangleTool.key(),
    ),
    row(
        SymbolMenuAction::Tool(SymbolTool::Circle),
        ContextIcon::Circle,
        "Draw circle",
        DesignCommand::SymbolCircleTool.key(),
    ),
    row(
        SymbolMenuAction::Tool(SymbolTool::Arc),
        ContextIcon::Arc,
        "Draw arc",
        DesignCommand::SymbolArcTool.key(),
    ),
    row(
        SymbolMenuAction::Tool(SymbolTool::Polygon),
        ContextIcon::Polygon,
        "Draw polygon",
        DesignCommand::SymbolPolygonTool.key(),
    ),
    row(
        SymbolMenuAction::Tool(SymbolTool::Text),
        ContextIcon::Text,
        "Place text",
        DesignCommand::SymbolTextTool.key(),
    ),
    ContextEntry::Separator,
    row(
        SymbolMenuAction::Fit,
        ContextIcon::Fit,
        "Fit symbol",
        ids::ZOOM_FIT,
    ),
];

/// The shape being drawn's rows: Enter, Backspace and Escape, as rows.
const DRAWING_ROWS: &[ContextEntry<Row>] = &[
    ContextEntry::Command(Row {
        action: SymbolMenuAction::Finish,
        icon: None,
        label: "Finish",
        key: RowKey::Canvas(egui::Key::Enter),
    }),
    ContextEntry::Command(Row {
        action: SymbolMenuAction::RemoveLastPoint,
        icon: None,
        label: "Remove last point",
        key: RowKey::Canvas(egui::Key::Backspace),
    }),
    row(
        SymbolMenuAction::Cancel,
        ContextIcon::Close,
        "Cancel",
        ids::CANCEL,
    ),
];

fn rows(target: SymbolMenuTarget) -> &'static [ContextEntry<Row>] {
    match target {
        SymbolMenuTarget::Selection => SELECTION_ROWS,
        SymbolMenuTarget::Canvas => CANVAS_ROWS,
        SymbolMenuTarget::Drawing => DRAWING_ROWS,
    }
}

/// Open, draw and answer the canvas's context menu for this frame.
pub(super) fn handle_context_menu(
    state: &mut CanvasParts<'_>,
    document: &mut SymbolDocument,
    metadata: &mut SymbolEditorMetadata,
    viewport: SymbolViewport,
    response: &Response,
) {
    let opening = context_surface::opening(response, false);
    if !opening.needs_contents() {
        context_surface::close::<SymbolMenuBinding>(response);
        state.design.symbol.editor.menu = None;
        return;
    }
    let anchor = if opening.secondary_clicked {
        let pressed = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos());
        if let Some(pos) = pressed {
            let target = symbol_menu::pointer_target(
                &mut state.design.symbol.editor,
                document,
                metadata,
                viewport,
                pos,
            );
            state.design.symbol.editor.menu = Some((target, viewport.screen_to_world(pos)));
        }
        pressed
    } else {
        // Opened from the keyboard, the menu stands at the selection it acts
        // on, or at the pointer with nothing selected.
        opening.keyboard_open.then(|| {
            let editor = &mut state.design.symbol.editor;
            let selection = editor.effective_selection();
            let at = selection_pivot(document, metadata, &selection)
                .or(editor.pointer)
                .unwrap_or_else(|| viewport.screen_to_world(viewport.rect.center()));
            editor.menu = Some((symbol_menu::keyboard_target(editor), at));
            viewport.world_to_screen(at)
        })
    };
    let Some(view) = menu_view(state, document, &response.ctx) else {
        context_surface::close::<SymbolMenuBinding>(response);
        state.design.symbol.editor.menu = None;
        return;
    };
    // What a long press landed on, now the selection, which its menu
    // keeps clear of.
    let pressed = (opening.secondary_clicked && response.long_touched())
        .then(|| {
            rspice_schematic_editor::symbol_editor::arrange::selection_bounds(
                document,
                metadata,
                &state.design.symbol.editor.selection,
            )
            .into_iter()
            .map(|(_, a, b)| {
                egui::Rect::from_two_pos(viewport.world_to_screen(a), viewport.world_to_screen(b))
            })
            .reduce(|all, one| all.union(one))
        })
        .flatten();
    let output = context_surface::show(response, opening, anchor, pressed, &view);
    if let Some(request) = output.request {
        apply_menu_request(state, document, metadata, viewport, request);
    }
    if !output.open {
        state.design.symbol.editor.menu = None;
    }
}

/// What the open menu is bound to: the symbol in front, its selection and
/// tool, and what the menu was opened on and where.
fn menu_binding(state: &CanvasParts<'_>) -> Option<SymbolMenuBinding> {
    let editor = &state.design.symbol.editor;
    let (target, click_pos) = editor.menu?;
    Some(SymbolMenuBinding {
        source: state.symbol_editor_request_source(),
        selection: editor.effective_selection(),
        tool: editor.tool,
        target,
        click_pos,
    })
}

fn menu_view(
    state: &CanvasParts<'_>,
    document: &SymbolDocument,
    ctx: &Context,
) -> Option<ContextMenuView<SymbolMenuBinding, SymbolMenuAction>> {
    let binding = menu_binding(state)?;
    let entries = rows(binding.target)
        .iter()
        .filter(|entry| match entry {
            ContextEntry::Command(row) => offered(&binding.selection, row.action),
            ContextEntry::Separator => true,
        })
        .map(|entry| match entry {
            ContextEntry::Separator => ContextEntry::Separator,
            ContextEntry::Command(row) => ContextEntry::Command(resolve_row(state, ctx, *row)),
        })
        .collect();
    Some(ContextMenuView {
        summary: symbol_menu::summary(document, &binding),
        binding,
        entries,
        choices: Vec::new(),
        pages: Vec::new(),
    })
}

/// Whether the menu offers `action` on `selection`: Cut, Copy and Duplicate
/// only on a pin or a shape.
fn offered(selection: &SymbolSelection, action: SymbolMenuAction) -> bool {
    !matches!(
        action,
        SymbolMenuAction::Cut | SymbolMenuAction::Copy | SymbolMenuAction::Duplicate
    ) || selection.holds_drawing()
}

/// One row as the menu draws it: available or not and why, with its key.
fn resolve_row(
    state: &CanvasParts<'_>,
    ctx: &Context,
    row: Row,
) -> ContextCommand<SymbolMenuAction> {
    let (enabled, disabled_reason) = availability(state, row.action);
    let shortcut = match row.key {
        RowKey::Command(key) => state.model.preferences.shortcuts().resolved_label(
            state.commands,
            key,
            crate::workbench::app_state::runtime_command_platform(ctx),
            ctx.os(),
        ),
        RowKey::Canvas(key) => key.name().to_owned(),
    };
    ContextCommand {
        action: row.action,
        icon: row.icon,
        label: row.label,
        shortcut,
        enabled,
        disabled_reason,
        checked: None,
    }
}

/// Whether `action` can run now, and why not when it cannot: what its
/// command answers, for the commands.
fn availability(state: &CanvasParts<'_>, action: SymbolMenuAction) -> (bool, &'static str) {
    let editor = &state.design.symbol.editor;
    let selection = editor.effective_selection();
    let read_only = state.model.active_view_read_only();
    let refusal = match action {
        SymbolMenuAction::Rotate
        | SymbolMenuAction::Mirror
        | SymbolMenuAction::MirrorVertical
        | SymbolMenuAction::Cut
        | SymbolMenuAction::Duplicate
        | SymbolMenuAction::Delete => {
            if read_only {
                Some("the symbol is read-only")
            } else {
                selection.is_empty().then_some("select an editable object")
            }
        }
        SymbolMenuAction::Copy => selection.is_empty().then_some("select an object"),
        SymbolMenuAction::Paste => {
            if read_only {
                Some("the symbol is read-only")
            } else {
                editor
                    .clipboard
                    .is_empty()
                    .then_some("the clipboard is empty")
            }
        }
        SymbolMenuAction::Tool(_) => read_only.then_some("the symbol is read-only"),
        SymbolMenuAction::Fit | SymbolMenuAction::Cancel => None,
        SymbolMenuAction::Finish => {
            (!matches!(editor.tool, SymbolTool::Line | SymbolTool::Polygon)
                || editor.pending_polyline.is_empty())
            .then_some("only a line or a polygon being drawn is finished")
        }
        SymbolMenuAction::RemoveLastPoint => {
            if editor.text_draft.is_some() {
                Some("text is being typed")
            } else {
                (!editor.has_draft()).then_some("nothing is being drawn")
            }
        }
    };
    (refusal.is_none(), refusal.unwrap_or(""))
}

fn apply_menu_request(
    state: &mut CanvasParts<'_>,
    document: &mut SymbolDocument,
    metadata: &mut SymbolEditorMetadata,
    viewport: SymbolViewport,
    request: ContextMenuRequest<SymbolMenuBinding, SymbolMenuAction>,
) {
    let offered = rows(request.binding.target)
        .iter()
        .find_map(|entry| match entry {
            ContextEntry::Command(row) if row.action == request.action => Some(*row),
            _ => None,
        });
    let Some(row) = offered.filter(|row| self::offered(&request.binding.selection, row.action))
    else {
        return;
    };
    if menu_binding(state).as_ref() != Some(&request.binding)
        || state.application_modal_open()
        || !availability(state, request.action).0
    {
        return;
    }
    let click = request.binding.click_pos;
    let here = Some((f64::from(click.x), f64::from(click.y)));
    let modal_open = state.application_modal_open();
    match request.action {
        SymbolMenuAction::Paste => paste_symbol_shape(
            &mut state.design.symbol,
            state.model,
            state.workbench,
            here,
            None,
            modal_open,
        ),
        SymbolMenuAction::Duplicate => duplicate_selected_symbol_shape(
            &mut state.design.symbol,
            state.model,
            state.workbench,
            here,
            None,
            modal_open,
        ),
        SymbolMenuAction::Finish | SymbolMenuAction::RemoveLastPoint => {
            let finish = request.action == SymbolMenuAction::Finish;
            let editor = &state.design.symbol.editor;
            let request = SymbolCanvasRequest {
                source: state.symbol_editor_request_source(),
                tool: editor.tool,
                selection: editor.effective_selection(),
                viewport,
                input: SymbolCanvasInput {
                    pointer: viewport.world_to_screen(editor.pointer.unwrap_or(click)),
                    finish,
                    remove_last_point: !finish,
                    ..SymbolCanvasInput::default()
                },
            };
            apply_canvas_request(state, document, metadata, request);
        }
        _ => {
            if let RowKey::Command(key) = row.key {
                state.workbench.outbox.push(Execute(key));
            }
        }
    }
}
