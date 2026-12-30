//! The workbench commands the design feature takes a part in.
//!
//! The view commands move the open schematic's or symbol's viewport. Results
//! takes them first where it is in front; the design feature takes them in a
//! schematic or symbol editor, and nowhere else is there a view to move.
//! Each acts on the innermost view: a symbol edited in place, then the
//! symbol editor, then the schematic.
//!
//! The edit commands (Cut, Copy, Paste, Duplicate, Delete, Select all and
//! Deselect all) act on the selection in a schematic or symbol editor;
//! Results takes Copy first where it is in front. In the Stimulus Library,
//! Copy, Paste, Duplicate and Delete act on the stimuli the list selects:
//! Copy takes them as a stimulus file holds them, Paste brings them in as
//! Import does, and Delete asks first where it must. Find opens the
//! Navigator's search from anywhere but a Verilog-A cell view; a workspace
//! whose navigator has its own search box finds in that one.
//!
//! Undo and Redo step the design's histories everywhere the shell lets the
//! key through: the shell steps the netlist page's own history first. While
//! a wire or bus is being drawn, Undo takes back its last point, as
//! Backspace does, and Redo waits for the route to end. In the Stimulus
//! Library they take only a change to the stimuli.
//!
//! Cancel lets go of the innermost thing the design workspace holds, from
//! any workspace: the shell asks the design feature first, Results after it.

use rspice_schematic_editor::symbol_editor::commands::finish_cancel;
use rspice_schematic_editor::view::navigation::ZoomRequest;

use crate::state::ViewType;
use crate::state::stimulus_library::definition::StimulusId;
use crate::workbench::app::actions::stimulus;
use crate::workbench::app::actions::workspace::history::tolerance_step_comes_first;
use crate::workbench::app::actions::workspace::symbol_in_place::{
    SymbolInPlaceExit, in_place_bounds, in_place_placement, in_place_session, in_place_session_mut,
    symbol_in_place_canvas_idle,
};
use crate::workbench::app::actions::workspace::{
    HistoryDirection, HistoryStepParts, history_step_refusal, stimulus_step_available,
    take_history_step,
};
use crate::workbench::app::actions::{
    cancel_symbol_gesture, copy_selected_symbol_shape, delete_selected_symbol_item,
    duplicate_selected_symbol_shape, paste_symbol_shape, select_all_symbol_items,
};
use crate::workbench::app::dialogs::selection::commands::{
    schematic_paste_refusal, schematic_selection_has_deletable_object,
    schematic_selection_has_duplicable_object, schematic_selection_has_live_object,
    select_all_refusal,
};
use crate::workbench::app::{
    cancel_armed_move_selection_in, cancel_armed_stretch_selection_in, cancel_floating_paste_in,
    copy_active_schematic_selection, cut_schematic_selection, delete_schematic_selection,
    duplicate_schematic_selection, paste_schematic_clipboard, return_to_array_form,
    select_all_schematic_objects,
};
use crate::workbench::app_state::Model;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::{Cx, Reads, RoutedCommand, RoutedRefusal};
use crate::workbench::framework::requests::FocusNavigatorSearch;
use crate::workbench::slots::DesignState;
use crate::workbench::state::{Drawer, WorkbenchSession, Workspace};

use super::DesignFeature;

/// How far one Zoom in or Zoom out magnifies.
const COMMAND_ZOOM_FACTOR: f64 = 1.2;

pub(super) const ROUTED: &[RoutedCommand<DesignFeature>] = &[
    RoutedCommand {
        key: ids::ZOOM_IN,
        takes: canvas_zoom,
        enabled: |_| true,
        execute: zoom_in,
    },
    RoutedCommand {
        key: ids::ZOOM_OUT,
        takes: canvas_zoom,
        enabled: |_| true,
        execute: zoom_out,
    },
    RoutedCommand {
        key: ids::ZOOM_FIT,
        takes: in_editor,
        enabled: |_| true,
        execute: zoom_fit,
    },
    RoutedCommand {
        key: ids::ZOOM_ONE_TO_ONE,
        takes: canvas_zoom,
        enabled: |_| true,
        execute: zoom_one_to_one,
    },
    RoutedCommand {
        key: ids::ZOOM_TO_SELECTION,
        takes: in_editor,
        enabled: |reads| {
            if symbol_editor(reads.wb.workspace, reads.model) {
                !reads.state.symbol.editor.effective_selection().is_empty()
            } else {
                schematic_selection_has_live_object(&reads.model.schematic)
            }
        },
        execute: zoom_to_selection,
    },
    RoutedCommand {
        key: ids::ZOOM_BOX,
        takes: in_editor,
        enabled: |_| true,
        execute: |cx| {
            if symbol_editor(cx.wb.workspace, cx.model) {
                cx.state.symbol.editor.zoom_box.arm();
            } else {
                cx.wb.activate(Workspace::Design);
                cx.model.schematic.session.editor.zoom_box.arm();
            }
        },
    },
    RoutedCommand {
        key: ids::ZOOM_PREVIOUS,
        takes: in_editor,
        enabled: can_step_back,
        execute: zoom_previous,
    },
    RoutedCommand {
        key: ids::CUT,
        takes: |reads| in_editor(reads) || in_stimulus_library(reads),
        enabled: can_cut,
        execute: cut_selection,
    },
    RoutedCommand {
        key: ids::COPY,
        takes: |reads| in_editor(reads) || in_stimulus_library(reads),
        enabled: can_copy,
        execute: copy_selection,
    },
    RoutedCommand {
        key: ids::PASTE,
        takes: |reads| in_editor(reads) || in_stimulus_library(reads),
        enabled: can_paste,
        execute: paste_clipboard,
    },
    RoutedCommand {
        key: ids::DUPLICATE,
        takes: |reads| in_editor(reads) || in_stimulus_library(reads),
        enabled: can_duplicate,
        execute: duplicate_selection,
    },
    RoutedCommand {
        key: ids::DELETE,
        takes: |reads| in_editor(reads) || in_stimulus_library(reads),
        enabled: can_delete,
        execute: delete_selection,
    },
    RoutedCommand {
        key: ids::SELECT_ALL,
        takes: |reads| in_editor(reads) || in_stimulus_library(reads),
        enabled: |reads| {
            if in_stimulus_library(reads) {
                !reads
                    .model
                    .workspace
                    .content
                    .stimulus_library
                    .definitions()
                    .is_empty()
            } else {
                select_all_refused(reads).is_none()
            }
        },
        execute: select_all,
    },
    RoutedCommand {
        key: ids::DESELECT_ALL,
        takes: in_editor,
        enabled: has_selection,
        execute: deselect_all,
    },
    // A symbol's navigator lists its few pins and shapes with no search box
    // to type into, so Find has nothing to offer there.
    RoutedCommand {
        key: ids::FIND_IN_DESIGN,
        takes: finds_in_design,
        enabled: |reads| !symbol_editor(reads.wb.workspace, reads.model),
        execute: find_in_design,
    },
    RoutedCommand {
        key: ids::UNDO,
        takes: steps_a_design_history,
        enabled: can_undo,
        execute: undo,
    },
    RoutedCommand {
        key: ids::REDO,
        takes: steps_a_design_history,
        enabled: can_redo,
        execute: redo,
    },
    RoutedCommand {
        key: ids::CANCEL,
        takes: |reads| cancel_step(reads.state, reads.model, reads.wb).is_some(),
        enabled: |_| true,
        execute: cancel,
    },
];

/// Why the design feature refuses the routed commands it takes, where its
/// refusal is known before the press: the sentence each would say.
pub(super) const ROUTED_REFUSALS: &[RoutedRefusal<DesignFeature>] = &[
    RoutedRefusal {
        key: ids::PASTE,
        refusal: paste_refusal,
    },
    RoutedRefusal {
        key: ids::SELECT_ALL,
        refusal: |reads| select_all_refused(reads).map(str::to_owned),
    },
    RoutedRefusal {
        key: ids::DELETE,
        refusal: delete_refusal,
    },
    RoutedRefusal {
        key: ids::CUT,
        refusal: |reads| {
            in_stimulus_library(reads)
                .then(|| stimuli_delete_refusal(reads))
                .flatten()
        },
    },
    RoutedRefusal {
        key: ids::UNDO,
        refusal: |reads| history_refusal(reads, HistoryDirection::Undo),
    },
    RoutedRefusal {
        key: ids::REDO,
        refusal: |reads| history_refusal(reads, HistoryDirection::Redo),
    },
];

/// Whether the symbol editor is in front: a symbol open in the Design
/// workspace, the one workspace that draws it. A symbol left open there is
/// not in front while another workspace is.
pub(super) fn symbol_editor(workspace: Workspace, model: &Model) -> bool {
    workspace == Workspace::Design
        && model.workspace.content.active_view_type() == Some(ViewType::Symbol)
}

/// Whether a schematic or testbench is in front in the Design workspace,
/// which a project opened from a deck that has no schematic drawn does not
/// have.
fn schematic_editor(workspace: Workspace, model: &Model) -> bool {
    workspace == Workspace::Design
        && matches!(
            model.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        )
        && !model.is_netlist_first_without_schematic()
}

fn in_editor(reads: &Reads<'_, DesignFeature>) -> bool {
    symbol_editor(reads.wb.workspace, reads.model) || in_schematic(reads)
}

/// Whether the Stimulus Library is in front.
fn in_stimulus_library(reads: &Reads<'_, DesignFeature>) -> bool {
    reads.wb.workspace == Workspace::Stimulus
}

/// Zoom in, out and 100% are the canvas's unless a source editor is in
/// front, whose text they size instead.
fn canvas_zoom(reads: &Reads<'_, DesignFeature>) -> bool {
    in_editor(reads) && reads.wb.active_source_editor.is_none()
}

fn in_schematic(reads: &Reads<'_, DesignFeature>) -> bool {
    schematic_editor(reads.wb.workspace, reads.model)
}

fn zoom_in(cx: &mut Cx<'_, DesignFeature>) {
    if let Some(session) = in_place_session_mut(&mut cx.state.symbol.in_place, cx.model) {
        session.zoom_request = Some(ZoomRequest::By(COMMAND_ZOOM_FACTOR));
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        cx.state.symbol.editor.zoom_request = Some(ZoomRequest::By(COMMAND_ZOOM_FACTOR));
    } else {
        cx.model.schematic.session.editor.zoom_request = Some(ZoomRequest::By(COMMAND_ZOOM_FACTOR));
    }
}

fn zoom_out(cx: &mut Cx<'_, DesignFeature>) {
    if let Some(session) = in_place_session_mut(&mut cx.state.symbol.in_place, cx.model) {
        session.zoom_request = Some(ZoomRequest::By(COMMAND_ZOOM_FACTOR.recip()));
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        cx.state.symbol.editor.zoom_request = Some(ZoomRequest::By(COMMAND_ZOOM_FACTOR.recip()));
    } else {
        cx.model.schematic.session.editor.zoom_request =
            Some(ZoomRequest::By(COMMAND_ZOOM_FACTOR.recip()));
    }
}

/// Fit frames the symbol edited in place on its parent, fits the symbol
/// editor's drawing, or fits the schematic's drawing sheet.
fn zoom_fit(cx: &mut Cx<'_, DesignFeature>) {
    if let Some(bounds) = in_place_session(&cx.state.symbol.in_place, cx.model)
        .and_then(|session| in_place_bounds(session, cx.model))
        && let Some(session) = in_place_session_mut(&mut cx.state.symbol.in_place, cx.model)
    {
        session.zoom_request = Some(ZoomRequest::Frame(bounds));
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        cx.state.symbol.editor.needs_fit = true;
    } else {
        let editor = &mut cx.model.schematic.session.editor;
        editor.needs_drawing_sheet_fit = true;
        editor.needs_fit = false;
    }
}

fn zoom_one_to_one(cx: &mut Cx<'_, DesignFeature>) {
    if let Some(session) = in_place_session_mut(&mut cx.state.symbol.in_place, cx.model) {
        session.zoom_request = Some(ZoomRequest::To(1.0));
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        cx.state.symbol.editor.zoom_request = Some(ZoomRequest::To(1.0));
    } else {
        cx.model.schematic.session.editor.zoom_request = Some(ZoomRequest::To(1.0));
    }
}

/// Frame the selection: the symbol's pins and shapes, on the parent sheet
/// where the symbol is edited in place, or the schematic's objects.
fn zoom_to_selection(cx: &mut Cx<'_, DesignFeature>) {
    if symbol_editor(cx.wb.workspace, cx.model) {
        let selection = cx.state.symbol.editor.effective_selection();
        let placement = in_place_session(&cx.state.symbol.in_place, cx.model)
            .and_then(|session| in_place_placement(session, cx.model))
            .unwrap_or_default();
        let Some(bounds) = symbol_selection_bounds(cx.model, &selection, placement) else {
            return;
        };
        if let Some(session) = in_place_session_mut(&mut cx.state.symbol.in_place, cx.model) {
            session.zoom_request = Some(ZoomRequest::Frame(bounds));
        } else {
            cx.state.symbol.editor.zoom_request = Some(ZoomRequest::Frame(bounds));
        }
        return;
    }
    let symbol_context = cx.model.schematic_symbol_context();
    let schematic = &cx.model.schematic;
    if let Some((min_x, min_y, max_x, max_y)) =
        symbol_context.selection_bounds(schematic.document(), &schematic.session.editor.selection)
    {
        cx.model.schematic.session.editor.zoom_request = Some(ZoomRequest::Frame((
            f64::from(min_x),
            f64::from(min_y),
            f64::from(max_x),
            f64::from(max_y),
        )));
    }
}

/// The extent of the selected pins and shapes, carried by `placement` into
/// the plane the canvas frames: the identity in the symbol's own view, the
/// instance's transform onto its parent sheet in place.
fn symbol_selection_bounds(
    model: &Model,
    selection: &rspice_schematic_editor::symbol_editor::session::SymbolSelection,
    placement: rspice_schematic_editor::symbol_editor::placement::SymbolPlacement,
) -> Option<(f64, f64, f64, f64)> {
    use rspice_design_model::Point;
    let document = model.load_active_symbol_document().ok()?;
    let (min, max) = rspice_schematic_editor::symbol_editor::commands::clipboard_from_selection(
        &document, selection,
    )
    .bounds()?;
    let corners = [min, max, Point::new(min.x, max.y), Point::new(max.x, min.y)]
        .map(|corner| placement.place(corner));
    let low = |pick: fn(&Point) -> i32| corners.iter().map(pick).min().map(f64::from);
    let high = |pick: fn(&Point) -> i32| corners.iter().map(pick).max().map(f64::from);
    Some((
        low(|point| point.x)?,
        low(|point| point.y)?,
        high(|point| point.x)?,
        high(|point| point.y)?,
    ))
}

/// Whether the view in front has one to step back to.
fn can_step_back(reads: &Reads<'_, DesignFeature>) -> bool {
    if let Some(session) = in_place_session(&reads.state.symbol.in_place, reads.model) {
        session.view_history.can_step_back()
    } else if symbol_editor(reads.wb.workspace, reads.model) {
        reads.state.symbol.editor.view_history.can_step_back()
    } else {
        reads
            .model
            .schematic
            .session
            .editor
            .view_history
            .can_step_back()
    }
}

/// The view in front steps back to the one it showed before; stepping back
/// is not itself a view the history keeps.
fn zoom_previous(cx: &mut Cx<'_, DesignFeature>) {
    if let Some(session) = in_place_session_mut(&mut cx.state.symbol.in_place, cx.model) {
        if let Some(view) = session.view_history.step_back() {
            (session.zoom, session.pan) = view;
        }
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        let editor = &mut cx.state.symbol.editor;
        if let Some(view) = editor.view_history.step_back() {
            (editor.zoom, editor.pan) = view;
        }
    } else {
        let editor = &mut cx.model.schematic.session.editor;
        if let Some(view) = editor.view_history.step_back() {
            (editor.zoom, editor.pan) = view;
        }
    }
}

/// Whether the symbol editor's selection can be cut, duplicated or deleted:
/// the symbol can change and something is selected.
fn symbol_selection_editable(reads: &Reads<'_, DesignFeature>) -> bool {
    !reads.model.active_view_read_only()
        && !reads.state.symbol.editor.effective_selection().is_empty()
}

fn symbol_selection_copyable(reads: &Reads<'_, DesignFeature>) -> bool {
    reads
        .state
        .symbol
        .editor
        .effective_selection()
        .holds_drawing()
}

fn can_cut(reads: &Reads<'_, DesignFeature>) -> bool {
    if in_stimulus_library(reads) {
        can_delete(reads)
    } else if symbol_editor(reads.wb.workspace, reads.model) {
        symbol_selection_editable(reads) && symbol_selection_copyable(reads)
    } else {
        !reads.model.schematic_edit_read_only()
            && schematic_selection_has_live_object(&reads.model.schematic)
    }
}

fn can_copy(reads: &Reads<'_, DesignFeature>) -> bool {
    if in_stimulus_library(reads) {
        has_chosen_stimulus(reads)
    } else if symbol_editor(reads.wb.workspace, reads.model) {
        symbol_selection_copyable(reads)
    } else {
        schematic_selection_has_live_object(&reads.model.schematic)
    }
}

fn can_paste(reads: &Reads<'_, DesignFeature>) -> bool {
    if in_stimulus_library(reads) {
        reads.model.stimuli_refusal().is_none() && reads.state.stimulus_clipboard.is_some()
    } else if symbol_editor(reads.wb.workspace, reads.model) {
        !reads.model.active_view_read_only() && !reads.state.symbol.editor.clipboard.is_empty()
    } else {
        !reads.model.drawing_in_front_read_only()
            && !reads.state.schematic_clipboard.is_empty()
            && schematic_paste_refusal(reads.model, &reads.state.schematic_clipboard).is_none()
    }
}

/// Why Paste refuses what the clipboard holds: stimuli into a read-only
/// project, or an instance of the cell being edited into that cell. An
/// empty clipboard and a read-only drawing keep the shell's sentences.
fn paste_refusal(reads: &Reads<'_, DesignFeature>) -> Option<String> {
    if in_stimulus_library(reads) {
        reads
            .state
            .stimulus_clipboard
            .as_ref()
            .and(reads.model.stimuli_refusal())
            .map(str::to_owned)
    } else if symbol_editor(reads.wb.workspace, reads.model)
        || reads.model.drawing_in_front_read_only()
        || reads.state.schematic_clipboard.is_empty()
    {
        None
    } else {
        schematic_paste_refusal(reads.model, &reads.state.schematic_clipboard)
    }
}

fn can_duplicate(reads: &Reads<'_, DesignFeature>) -> bool {
    if in_stimulus_library(reads) {
        reads.model.stimuli_refusal().is_none() && has_chosen_stimulus(reads)
    } else if symbol_editor(reads.wb.workspace, reads.model) {
        symbol_selection_editable(reads) && symbol_selection_copyable(reads)
    } else {
        !reads.model.drawing_in_front_read_only()
            && schematic_selection_has_duplicable_object(&reads.model.schematic)
    }
}

fn can_delete(reads: &Reads<'_, DesignFeature>) -> bool {
    if in_stimulus_library(reads) {
        reads.model.stimuli_refusal().is_none()
            && has_chosen_stimulus(reads)
            && stimuli_delete_refusal(reads).is_none()
    } else if symbol_editor(reads.wb.workspace, reads.model) {
        symbol_selection_editable(reads) && symbol_vertex_delete_refusal(reads).is_none()
    } else {
        !reads.model.schematic_edit_read_only()
            && (schematic_selection_has_deletable_object(&reads.model.schematic)
                || super::hover_fallback(reads.state, reads.model).is_some())
    }
}

/// Why Delete refuses what is chosen: in the Stimulus Library, the delete
/// of the chosen stimuli; in the symbol editor, the picked point's; on a
/// schematic, somebody else is changing it.
fn delete_refusal(reads: &Reads<'_, DesignFeature>) -> Option<String> {
    if in_stimulus_library(reads) {
        stimuli_delete_refusal(reads)
    } else if in_schematic(reads) {
        reads.model.held_by_somebody_else()
    } else {
        symbol_vertex_delete_refusal(reads).map(str::to_owned)
    }
}

/// Why deleting the stimuli the library chooses is refused, where that is
/// known before the press: a read-only project first, as Paste says it.
fn stimuli_delete_refusal(reads: &Reads<'_, DesignFeature>) -> Option<String> {
    let chosen = stimulus::chosen_stimuli(
        reads.state.selected_stimulus_definition.as_deref(),
        &reads.state.stimulus_browser,
        reads.model,
    );
    if chosen.is_empty() {
        return None;
    }
    reads.model.stimuli_delete_refusal(&chosen)
}

/// Why Delete in the symbol editor leaves the picked point on its line: a
/// line keeps two points and a polygon three corners.
fn symbol_vertex_delete_refusal(reads: &Reads<'_, DesignFeature>) -> Option<&'static str> {
    let editor = &reads.state.symbol.editor;
    if !symbol_editor(reads.wb.workspace, reads.model)
        || editor.selected_vertex.is_none()
        || reads.model.active_view_read_only()
    {
        return None;
    }
    let document = reads.model.load_active_symbol_document().ok()?;
    rspice_schematic_editor::symbol_editor::commands::delete_vertex_refusal(editor, &document)
}

/// Why Select all on the schematic selects nothing: the selection filter
/// keeps out everything the sheet holds.
fn select_all_refused(reads: &Reads<'_, DesignFeature>) -> Option<&'static str> {
    if !in_schematic(reads) {
        return None;
    }
    select_all_refusal(reads.state.schematic_selection_filter, reads.model)
}

/// Whether the library has a stimulus selected for a command to act on.
fn has_chosen_stimulus(reads: &Reads<'_, DesignFeature>) -> bool {
    !stimulus::chosen_stimuli(
        reads.state.selected_stimulus_definition.as_deref(),
        &reads.state.stimulus_browser,
        reads.model,
    )
    .is_empty()
}

/// The stimuli the library's selection names.
fn chosen_stimuli(cx: &Cx<'_, DesignFeature>) -> Vec<StimulusId> {
    stimulus::chosen_stimuli(
        cx.state.selected_stimulus_definition.as_deref(),
        &cx.state.stimulus_browser,
        cx.model,
    )
}

/// Cut in the library is Copy, then Delete: the copy changes nothing in the
/// project, so the delete, with its question and its refusals, is the one
/// step Undo takes back. A refused delete copies nothing either.
fn cut_selection(cx: &mut Cx<'_, DesignFeature>) {
    if cx.wb.workspace == Workspace::Stimulus {
        if let Some(refusal) = cx.model.stimuli_refusal() {
            cx.wb.prompt_warning(refusal);
            return;
        }
        let chosen = chosen_stimuli(cx);
        if stimulus::copy_stimuli(&chosen, &mut cx.state.stimulus_clipboard, cx.model, cx.wb) {
            stimulus::request_delete(chosen, cx.state.stimulus_parts(), cx.model, cx.wb);
        }
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        if !cx.state.symbol.editor.effective_selection().holds_drawing() {
            return;
        }
        let modal_open = cx.application_modal_open();
        delete_selected_symbol_item(&mut cx.state.symbol, cx.model, cx.wb, modal_open, true);
    } else {
        cut_schematic_selection(&mut cx.state.schematic_clipboard, cx.model, cx.wb);
    }
}

/// Copy keeps only what the active sheet shows of the schematic's
/// selection, then copies it.
fn copy_selection(cx: &mut Cx<'_, DesignFeature>) {
    if cx.wb.workspace == Workspace::Stimulus {
        let chosen = chosen_stimuli(cx);
        stimulus::copy_stimuli(&chosen, &mut cx.state.stimulus_clipboard, cx.model, cx.wb);
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        if cx.state.symbol.editor.effective_selection().holds_drawing() {
            copy_selected_symbol_shape(&mut cx.state.symbol, cx.model, cx.wb);
        }
    } else {
        cx.model.retain_selection_on_active_sheet();
        copy_active_schematic_selection(&mut cx.state.schematic_clipboard, cx.model);
    }
}

fn paste_clipboard(cx: &mut Cx<'_, DesignFeature>) {
    if cx.wb.workspace == Workspace::Stimulus {
        let state = &mut *cx.state;
        let clipboard = state.stimulus_clipboard.clone();
        stimulus::paste_stimuli(
            clipboard.as_deref(),
            &mut state.stimulus_exchange,
            crate::workbench::app::actions::stimulus::LibraryParts {
                selection: &mut state.selected_stimulus_definition,
                editor: &mut state.stimulus_editor,
                browser: &mut state.stimulus_browser,
            },
            cx.model,
            cx.wb,
        );
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        let modal_open = cx.application_modal_open();
        paste_symbol_shape(
            &mut cx.state.symbol,
            cx.model,
            cx.wb,
            cx.state.canvas_hover,
            cx.state.canvas_view_center,
            modal_open,
        );
    } else {
        paste_schematic_clipboard(cx.state.floating_copy_parts(), cx.model, cx.wb);
    }
}

fn duplicate_selection(cx: &mut Cx<'_, DesignFeature>) {
    if cx.wb.workspace == Workspace::Stimulus {
        let chosen = chosen_stimuli(cx);
        stimulus::duplicate_definitions(&chosen, cx.state.stimulus_parts(), cx.model, cx.wb);
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        let modal_open = cx.application_modal_open();
        duplicate_selected_symbol_shape(
            &mut cx.state.symbol,
            cx.model,
            cx.wb,
            cx.state.canvas_hover,
            cx.state.canvas_view_center,
            modal_open,
        );
    } else {
        duplicate_schematic_selection(cx.state.floating_copy_parts(), cx.model, cx.wb);
    }
}

fn delete_selection(cx: &mut Cx<'_, DesignFeature>) {
    if cx.wb.workspace == Workspace::Stimulus {
        let chosen = chosen_stimuli(cx);
        stimulus::request_delete(chosen, cx.state.stimulus_parts(), cx.model, cx.wb);
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        let modal_open = cx.application_modal_open();
        delete_selected_symbol_item(&mut cx.state.symbol, cx.model, cx.wb, modal_open, false);
    } else {
        super::take_hover_fallback(cx.state, cx.model);
        delete_schematic_selection(cx.model, cx.wb);
    }
}

fn select_all(cx: &mut Cx<'_, DesignFeature>) {
    if cx.wb.workspace == Workspace::Stimulus {
        let library = &cx.model.workspace.content.stimulus_library;
        let open = cx
            .state
            .selected_stimulus_definition
            .as_deref()
            .and_then(|name| library.by_name(name))
            .map(|held| held.id());
        cx.state.stimulus_browser.select_all(library, open);
    } else if symbol_editor(cx.wb.workspace, cx.model) {
        select_all_symbol_items(&mut cx.state.symbol, cx.model, cx.wb);
    } else {
        select_all_schematic_objects(cx.state.schematic_selection_filter, cx.model, cx.wb);
    }
}

/// Whether the drawing in front has anything selected: the symbol's pins and
/// shapes, or the schematic's objects.
fn has_selection(reads: &Reads<'_, DesignFeature>) -> bool {
    if symbol_editor(reads.wb.workspace, reads.model) {
        !reads.state.symbol.editor.effective_selection().is_empty()
    } else {
        !reads.model.schematic.session.editor.selection.is_empty()
    }
}

/// Clear the drawing's selection: the symbol's in a symbol editor, the
/// active sheet's otherwise, in the session and in the sheet's buffer, as
/// Select all writes both.
fn deselect_all(cx: &mut Cx<'_, DesignFeature>) {
    if symbol_editor(cx.wb.workspace, cx.model) {
        cx.state.symbol.editor.clear_selection();
        return;
    }
    let model = &mut *cx.model;
    model.schematic.session.editor.selection.clear();
    let active_key = model.workspace.content.active_schematic_reference().key();
    if let Some(mut buffer) = model.workspace.schematic_editor_mut(&active_key) {
        buffer.editor.session.editor.selection.clear();
    }
}

/// Whether Find searches the design: anywhere but a Verilog-A cell view in
/// the Design workspace, which has no instances or nets to find. The shell
/// gives the netlist page's find to code before it routes the command.
fn finds_in_design(reads: &Reads<'_, DesignFeature>) -> bool {
    match reads.wb.workspace {
        Workspace::Design => !reads.model.workspace.content.active_view_is_hdl_source(),
        // The Models workspace finds its own parts.
        Workspace::Models => false,
        _ => true,
    }
}

/// Bring the Navigator forward on the Design workspace and focus its search
/// box, which is Find's field, with the Replace row folded. The box is the
/// Navigator tab's; the Component shelf that Place instance brings forward
/// has none.
///
/// A workspace whose navigator draws a search box of its own (the Stimulus
/// Library's and the Verify views') finds in that box and stays where it is:
/// Find there means find here.
fn find_in_design(cx: &mut Cx<'_, DesignFeature>) {
    cx.state.find_replace.replacing = false;
    let searches_its_own = matches!(cx.wb.workspace, Workspace::Stimulus | Workspace::Verify);
    if !searches_its_own {
        cx.wb.activate(Workspace::Design);
        cx.state.show_navigator();
    }
    cx.wb.navigator_visible = true;
    cx.wb.drawer = Some(Drawer::Navigator);
    cx.wb.outbox.push(FocusNavigatorSearch);
}

/// Whether `workspace` edits the simulation setup, so that its Undo and Redo
/// step the setup's own history: the Simulate pages, and the Verify views,
/// whose specification and acceptance edits are plan changes.
fn steps_the_setup(workspace: Workspace) -> bool {
    matches!(workspace, Workspace::Simulate | Workspace::Verify)
}

/// Whether Undo and Redo are the design feature's here: everywhere but
/// Results, which steps its own views' edits.
fn steps_a_design_history(reads: &Reads<'_, DesignFeature>) -> bool {
    reads.wb.workspace != Workspace::Results
}

/// Whether a wire or bus is being drawn on the schematic in front.
fn routing(reads: &Reads<'_, DesignFeature>) -> bool {
    let editor = &reads.model.schematic.session.editor;
    in_schematic(reads) && (editor.wire_drawing.active || editor.bus_drawing.active)
}

/// Whether Undo would take a step: on a Simulate page or a Verify view, where
/// the setup's own history holds one; while a route is being drawn, its last
/// point; elsewhere never while the project is read-only or a schematic edit
/// is under way; in the Stimulus Library where the newest step is a change
/// to the stimuli; and otherwise where the project's history, the setup's in
/// Design (whose Setup tab edits it), the symbol editor's or an editable
/// schematic's holds one.
fn can_undo(reads: &Reads<'_, DesignFeature>) -> bool {
    let model = reads.model;
    if tolerance_step_comes_first(
        model,
        &reads.state.symbol,
        reads.wb.workspace,
        HistoryDirection::Undo,
    ) {
        !reads.state.schematic_edit_in_progress(model) && model.can_undo_project_design()
    } else if steps_the_setup(reads.wb.workspace) {
        model.can_undo_simulation_setup()
    } else if routing(reads) {
        true
    } else if model.project_keeps_read_only(&model.workspace.content.active_view)
        || reads.state.schematic_edit_in_progress(model)
    {
        false
    } else if in_stimulus_library(reads) {
        stimulus_step_available(model, &reads.state.symbol, HistoryDirection::Undo)
    } else if history_refusal(reads, HistoryDirection::Undo).is_some() {
        false
    } else if model.can_undo_project_design()
        || (reads.wb.workspace == Workspace::Design && model.can_undo_simulation_setup())
    {
        true
    } else if symbol_editor(reads.wb.workspace, model) {
        reads
            .state
            .symbol
            .history
            .can_undo(&model.workspace.content.active_key())
    } else {
        in_schematic(reads) && !model.drawing_in_front_read_only() && model.schematic.can_undo()
    }
}

/// Whether Redo would take a step, as [`can_undo`] answers for Undo. A route
/// being drawn holds the document still until it ends.
fn can_redo(reads: &Reads<'_, DesignFeature>) -> bool {
    let model = reads.model;
    if tolerance_step_comes_first(
        model,
        &reads.state.symbol,
        reads.wb.workspace,
        HistoryDirection::Redo,
    ) {
        !reads.state.schematic_edit_in_progress(model) && model.can_redo_project_design()
    } else if steps_the_setup(reads.wb.workspace) {
        model.can_redo_simulation_setup()
    } else if routing(reads)
        || model.project_keeps_read_only(&model.workspace.content.active_view)
        || reads.state.schematic_edit_in_progress(model)
    {
        false
    } else if in_stimulus_library(reads) {
        stimulus_step_available(model, &reads.state.symbol, HistoryDirection::Redo)
    } else if history_refusal(reads, HistoryDirection::Redo).is_some() {
        false
    } else if model.can_redo_project_design()
        || (reads.wb.workspace == Workspace::Design && model.can_redo_simulation_setup())
    {
        true
    } else if symbol_editor(reads.wb.workspace, model) {
        reads
            .state
            .symbol
            .history
            .can_redo(&model.workspace.content.active_key())
    } else {
        in_schematic(reads)
            && !model.drawing_in_front_read_only()
            && model.can_redo_active_schematic()
    }
}

/// Why Undo or Redo `direction` refuses here: the project step it would
/// take is held back because its document or references changed. A route
/// being drawn, a read-only project and an edit in progress keep the
/// shell's own sentences.
fn history_refusal(
    reads: &Reads<'_, DesignFeature>,
    direction: HistoryDirection,
) -> Option<String> {
    let model = reads.model;
    if routing(reads)
        || model.project_keeps_read_only(&model.workspace.content.active_view)
        || reads.state.schematic_edit_in_progress(model)
    {
        return None;
    }
    history_step_refusal(model, &reads.state.symbol, reads.wb.workspace, direction)
}

fn undo(cx: &mut Cx<'_, DesignFeature>) {
    if !steps_the_setup(cx.wb.workspace)
        && schematic_editor(cx.wb.workspace, cx.model)
        && cx.model.schematic.retract_route()
    {
        return;
    }
    take_history_step(cx, history_parts, None, HistoryDirection::Undo);
}

fn redo(cx: &mut Cx<'_, DesignFeature>) {
    take_history_step(cx, history_parts, None, HistoryDirection::Redo);
}

/// What a history step reads and writes of the design feature's context.
fn history_parts<'a>(cx: &'a mut Cx<'_, DesignFeature>) -> HistoryStepParts<'a> {
    HistoryStepParts {
        design: cx.state.history_parts(cx.model),
        model: &mut *cx.model,
        wb: &mut *cx.wb,
        runs: &mut *cx.runs,
        run_controller: &mut *cx.handles.run_controller,
        selected_model: cx.peers.models().selected_model(),
    }
}

/// What Cancel lets go of, innermost first.
#[derive(Debug, Clone, Copy)]
enum CancelStep {
    /// A pick another workspace armed on the schematic: the reader goes back
    /// to the field that asked, with nothing picked.
    SchematicPick,
    /// Nothing on the in-place symbol's canvas to cancel: Escape leaves the
    /// in-place edit, as Return does.
    LeaveSymbolInPlace,
    /// What the symbol editor holds: a drag or a carry, put back where it
    /// began; the shape being drawn, keeping its tool armed; with nothing
    /// part drawn, the tool itself.
    SymbolDraft,
    InlineEdit,
    /// A pointer edit on the schematic: the innermost active interaction.
    SchematicDrag,
    ZoomBox,
    DescendHierarchy,
    /// The floating copy; the drawing never changed.
    FloatingPaste,
    MoveSelection,
    StretchSelection,
    ArraySelection,
    Drawer,
    ObjectProperties,
    TabbedPropertyDialog,
}

/// The step Cancel takes here, or `None` when the design workspace holds
/// nothing for it to let go of.
fn cancel_step(state: &DesignState, model: &Model, wb: &WorkbenchSession) -> Option<CancelStep> {
    // An armed pick is given up before anything the view in front holds,
    // whatever that view is.
    let picking = wb.workspace == Workspace::Design && wb.schematic_pick.armed().is_some();
    Some(if picking {
        CancelStep::SchematicPick
    } else if symbol_editor(wb.workspace, model) {
        if symbol_in_place_canvas_idle(&state.symbol, model) {
            CancelStep::LeaveSymbolInPlace
        } else {
            CancelStep::SymbolDraft
        }
    } else if wb.workspace == Workspace::Design && wb.inline_edit.is_open() {
        CancelStep::InlineEdit
    } else if state.interaction.drag.owner.is_some() {
        CancelStep::SchematicDrag
    } else if model.schematic.session.editor.zoom_box.armed {
        CancelStep::ZoomBox
    } else if state.descend_hierarchy.open {
        CancelStep::DescendHierarchy
    } else if state.floating_paste.is_some() {
        CancelStep::FloatingPaste
    } else if state.move_selection.armed {
        CancelStep::MoveSelection
    } else if state.stretch_selection.armed {
        CancelStep::StretchSelection
    } else if state.array_selection.armed {
        CancelStep::ArraySelection
    } else if wb.drawer.is_some() {
        CancelStep::Drawer
    } else if state.object_properties.open {
        CancelStep::ObjectProperties
    } else if state.tabbed_property_dialog.open {
        CancelStep::TabbedPropertyDialog
    } else {
        return None;
    })
}

/// Whether Cancel changes anything on the drawing in front: there is a step
/// for it to take, or the canvas holds a tool, a selection or a lit net.
pub fn cancel_lets_go(state: &DesignState, model: &Model, wb: &WorkbenchSession) -> bool {
    match cancel_step(state, model, wb) {
        Some(CancelStep::SymbolDraft) => state.symbol.editor.cancellable(),
        Some(_) => true,
        None => schematic_editor(wb.workspace, model) && model.schematic.cancellable(),
    }
}

fn cancel(cx: &mut Cx<'_, DesignFeature>) {
    let Some(step) = cancel_step(cx.state, cx.model, cx.wb) else {
        return;
    };
    match step {
        CancelStep::LeaveSymbolInPlace => {
            super::navigation(cx).request_symbol_in_place_exit(SymbolInPlaceExit::Parent);
        }
        CancelStep::SymbolDraft => {
            if !cancel_symbol_gesture(&mut cx.state.symbol, cx.model, cx.wb) {
                finish_cancel(&mut cx.state.symbol.editor);
            }
        }
        CancelStep::SchematicPick => {
            if let Some(pick) = cx.wb.schematic_pick.cancel() {
                cx.wb.activate(pick.return_to);
            }
        }
        CancelStep::InlineEdit => cx.wb.inline_edit.discard_all(),
        CancelStep::SchematicDrag => {
            cx.state.interaction.drag.cancel_schematic_drag(cx.model);
        }
        CancelStep::ZoomBox => cx.model.schematic.session.editor.zoom_box.disarm(),
        CancelStep::DescendHierarchy => cx.state.descend_hierarchy.close(),
        CancelStep::FloatingPaste => {
            cancel_floating_paste_in(&mut cx.state.floating_paste, cx.wb);
        }
        CancelStep::MoveSelection => {
            cancel_armed_move_selection_in(&mut cx.state.move_selection, cx.model);
        }
        CancelStep::StretchSelection => {
            cancel_armed_stretch_selection_in(&mut cx.state.stretch_selection, cx.model);
        }
        // Esc on the canvas goes back to the form as it was filled in.
        CancelStep::ArraySelection => {
            return_to_array_form(&mut cx.state.array_selection, cx.model, None);
        }
        CancelStep::Drawer => cx.wb.close_drawer(),
        CancelStep::ObjectProperties => cx.state.object_properties.close(),
        CancelStep::TabbedPropertyDialog => {
            cx.state.tabbed_property_dialog.attempt_close();
        }
    }
}
