//! Schematic View for egui Application
//!
//! The main schematic canvas using egui's painter for vectorized rendering.
//! This will be optimized for 60fps with direct GPU rendering.

use std::sync::Arc;

use egui::Ui;

use crate::workbench::app::{symbol_context_revision, sync_active_schematic};
use crate::workbench::app_state::{Model, model_design_view};
use crate::workbench::framework::command_registry::Registry;
use crate::workbench::{slots::DesignState, state::WorkbenchSession};

use super::symbols::SymbolLibrary;

pub mod array_interaction;
mod bus_interaction;
pub mod context_menu;
mod difference_probe;
pub(crate) mod drawing_sheet;
mod edge_pan;
mod floating_paste;
#[cfg(any(test, feature = "test-support"))]
pub mod frame_cost;
#[cfg(any(test, feature = "test-support"))]
pub mod gesture_commits;
pub(crate) mod grid_snap_selection;
pub mod interaction;
pub mod keyboard_navigation;
pub(crate) mod label_reset;
pub mod mobile_controls;
pub mod move_interaction;
pub(crate) mod no_connect;
pub(crate) mod off_sheet_follow;
mod others;
pub(crate) mod part_sweep;
mod parts;
mod pick_chooser;
mod preview;
pub mod requests;
use rspice_schematic_editor::view::canvas_resize::{Camera, Resize, canvas_resized, note_fit};
pub use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
use rspice_schematic_editor::view::symbol_context::SelectionWindow;
pub mod scene;
pub(crate) mod select_same;
pub mod selection_drag;
pub(crate) mod selection_layout;
pub mod selection_transform;
pub mod sheet_visibility;
mod shelf_drag;
pub(crate) mod simulation_exclusion;
mod snap_resolution;
pub(crate) mod standard_value_snap;
pub mod stretch_interaction;
mod text_entry;
pub mod violations;
mod zoom_box;

use rspice_schematic_editor::view::{
    canvas, coordinates,
    cross_probe::{self, FailureSiteSelection, LocateSignalError},
    drawing, navigation, viewport,
};

/// The id the schematic and symbol canvases keep a refusal at the pointer
/// under: one canvas is in front at a time.
fn pointer_refusal_id() -> egui::Id {
    egui::Id::new("rspice.design.pointer-refusal")
}

/// Say the refusal a click or a key raised since the canvas last drew,
/// `pending`, beside the pointer, and keep saying it inside `painter`'s clip
/// until the reader moves on. A refusal raised with the pointer elsewhere,
/// over the inspector say, is not painted on the canvas.
pub(crate) fn say_pointer_refusal(painter: &egui::Painter, pending: &mut Option<String>) {
    let ctx = painter.ctx();
    if let Some(reason) = pending.take() {
        rspice_ui_kit::widgets::PointerRefusal::raise_at_pointer(ctx, pointer_refusal_id(), reason);
    }
    rspice_ui_kit::widgets::PointerRefusal::show(painter, pointer_refusal_id());
}

use self::coordinates::viewport_from_camera;
use self::interaction::handle_tool_interactions;
pub use self::interaction::{highlight_selected_net, selected_net};
use self::keyboard_navigation::handle_keyboard_object_navigation;
use self::navigation::handle_viewport_navigation;
pub(crate) use self::part_sweep::PartSweepPopover;
pub use self::part_sweep::PartSweepRequest;
use self::preview::{draw_interaction_previews, draw_shelf_drag_preview};
use self::scene::draw_scene;
pub use self::scene::transient_annotation_status;
use self::shelf_drag::{
    ShelfDropOutcome, can_accept_shelf_drop, commit_shelf_drop, handle_placement_transform_keys,
};
pub(crate) use self::text_entry::InstanceTextEntry;

pub(crate) use self::interaction::{
    ensure_probe_visible_with_feedback, ensure_retained_probe_visible_with_feedback,
    net_keep_refusal, net_plot_refusal, notice_sentence, probe_is_kept, probe_tool_refusal,
    probe_trace_plotted, toggle_kept_net_with_feedback, toggle_probe_with_feedback,
};
pub use self::mobile_controls::show as show_mobile_canvas_controls;
pub(crate) use self::others::paint_others;
pub use self::parts::{
    CanvasFacts, CanvasFrame, CanvasParts, canvas_frame_in, canvas_parts_in, canvas_parts_lent,
};
#[cfg(any(test, feature = "test-support"))]
pub use self::parts::{asked_dialog_waits, canvas_facts_lent, canvas_frame_lent};
pub use self::requests::{
    DesignSurfaceRequest, DifferencePlot, PlotProbedDifference, PlotProbedTrace, ProbePlot,
};
pub use self::shelf_drag::{SchematicShelfDragPayload, handle_pre_render_placement_transform};

/// Whether the typed component-shelf payload is currently over the schematic
/// canvas rectangle captured during the previous settled frame.
///
/// Application shortcut resolution runs before this frame's canvas response
/// exists, so it deliberately uses egui's retained response for the stable
/// canvas id. This closes the single-frame ordering gap for R/M drag-ghost
/// transforms without accepting a drop outside the canvas.
pub(crate) fn shelf_drag_over_schematic_canvas(ctx: &egui::Context) -> bool {
    egui::DragAndDrop::has_payload_of_type::<SchematicShelfDragPayload>(ctx)
        && canvas::contains_pointer(ctx)
}

/// Compose the editor's resolved symbols from the current app-owned sources,
/// as the model composes them.
pub fn schematic_symbol_context(state: &impl AsRef<Model>) -> SchematicSymbolContext {
    state.as_ref().schematic_symbol_context()
}

/// The resolved symbols a frame paints and hit-tests with.
///
/// Resolution is kept in the open document's session and handed back while
/// everything it was resolved from stands still: the library and buffer
/// revision, the topology, the pending placement, and every instance binding.
/// The canvas and the Sheet inspector therefore share one context, and a
/// steady frame resolves nothing.
pub(crate) fn frame_symbol_context(model: &mut Model) -> Arc<SchematicSymbolContext> {
    model.frame_symbol_context()
}

/// Pick up whatever an interaction changed under the frame's symbols.
/// Returns whether the context was resolved afresh.
fn refresh_symbol_context_after_interactions(
    model: &mut Model,
    symbol_context: &mut Arc<SchematicSymbolContext>,
) -> bool {
    let current = frame_symbol_context(model);
    let refreshed = !Arc::ptr_eq(&current, symbol_context);
    *symbol_context = current;
    refreshed
}

pub fn canvas_accessibility_view<'a>(
    state: &CanvasFacts<'a>,
) -> canvas::CanvasAccessibilityView<'a> {
    canvas::CanvasAccessibilityView {
        design: state.design_view(),
        editor: &state.model.schematic.session.editor,
        keyboard_focus: state.design.interaction.schematic_keyboard_focus,
        filter: state.design.schematic_selection_filter,
        traversal_enabled: state
            .model
            .preferences
            .toggle(crate::workbench::TogglePreference::CanvasKeyboardNavigation),
    }
}

pub fn schematic_accessibility_shortcuts(
    model: &Model,
    commands: &Registry,
    platform: crate::state::command_catalog::CommandPlatform,
    operating_system: egui::os::OperatingSystem,
) -> String {
    use crate::workbench::{design::commands::DesignCommand, framework::command_registry::ids};
    crate::workbench::app_state::accessibility_shortcut_summary(
        model.preferences.shortcuts(),
        commands,
        commands,
        platform,
        operating_system,
        &[
            DesignCommand::SelectTool.key(),
            DesignCommand::PlaceWire.key(),
            DesignCommand::PlaceBus.key(),
            DesignCommand::PlaceBusTap.key(),
            DesignCommand::PlaceJunction.key(),
            DesignCommand::PlaceNoConnect.key(),
            DesignCommand::PlaceProbe.key(),
            DesignCommand::PlacePin.key(),
            DesignCommand::PlaceText.key(),
            DesignCommand::PlaceRectangle.key(),
            DesignCommand::PlaceLine.key(),
            DesignCommand::PlacePolygon.key(),
            DesignCommand::PlaceArc.key(),
            DesignCommand::MoveSelection.key(),
            DesignCommand::StretchSelection.key(),
            DesignCommand::ArraySelection.key(),
            ids::ZOOM_FIT,
            ids::CANCEL,
        ],
    )
}

/// Query the same host-authorized geometry that selection uses.
pub(crate) fn drawn_failure_site_count(
    state: &impl AsRef<Model>,
    nets: &[String],
    devices: &[String],
) -> Result<usize, LocateSignalError> {
    let model = state.as_ref();
    let occurrence = model.workspace.content.occurrence_path();
    let view = cross_probe::CrossProbeView {
        document: model.schematic.document(),
        sheet_catalog: sheet_visibility::active_sheet_catalog(state),
        occurrence: &occurrence,
        net_to_points: model
            .active_sheet_net_geometry()
            .map(|geometry| &geometry.net_to_points),
    };
    cross_probe::drawn_failure_site_count(&view, nets, devices)
}

/// Mark a failed run's objects while retaining app ownership of map freshness.
pub(crate) fn select_failure_sites(
    model: &mut Model,
    nets: &[String],
    devices: &[String],
) -> Result<FailureSiteSelection, LocateSignalError> {
    let occurrence = model.workspace.content.occurrence_path();
    let sheet = model.active_sheet_id();
    let topology = model.schematic.topology_version();
    let key = model.workspace.content.active_schematic_reference().key();
    let (document, editor) = model.schematic.document_and_editor();
    let view = cross_probe::CrossProbeView {
        document,
        sheet_catalog: model
            .workspace
            .content
            .design_management
            .sheet_catalog(&key),
        occurrence: &occurrence,
        net_to_points: model
            .simulation
            .source
            .cross_probe
            .on_sheet_at(
                &model.workspace.content.active_view,
                model.workspace.content.occurrence_root(),
                &occurrence,
                topology,
                sheet,
            )
            .map(|geometry| &geometry.net_to_points),
    };
    cross_probe::select_failure_sites(&view, editor, nets, devices)
}

/// Render the schematic view (central canvas)
/// Set the canvas cursor once per frame, after every tool has acted, while
/// the pointer is over the canvas, a canvas drag is live, or a shelf drag is
/// over it (design D1 section 5).
fn set_canvas_cursor(
    ui: &Ui,
    response: &egui::Response,
    state: &CanvasFacts<'_>,
    viewport: &viewport::Viewport,
    symbols: &SchematicSymbolContext,
    shelf_drop: Option<bool>,
) {
    if !(response.hovered() || response.dragged() || shelf_drop.is_some()) {
        return;
    }
    let editor = &state.model.schematic.session.editor;
    let any_down = ui.input(|input| input.pointer.any_down());
    let pan_modifier = navigation::primary_pan_modifier_down(ui);
    let button_pan = state
        .model
        .preferences
        .canvas_navigation()
        .button_pan_active(ui, response);
    let context = rspice_schematic_editor::session::tool::CanvasCursorContext {
        panning: button_pan || (response.is_pointer_button_down_on() && pan_modifier),
        pan_armed: pan_modifier && !any_down,
        zoom_box: editor.zoom_box.armed || editor.zoom_box.drag.is_some(),
        shelf_drop,
        moving_selection: matches!(
            state.design.interaction.drag.drag_type,
            rspice_schematic_editor::session::drag::DragType::MoveSelection
                | rspice_schematic_editor::session::drag::DragType::MoveText(..)
                | rspice_schematic_editor::session::drag::DragType::MoveNetName(_)
                | rspice_schematic_editor::session::drag::DragType::ConductorSegment(..)
        ),
        on_partner_reference: !any_down
            && editor.tool == rspice_schematic_editor::session::tool::Tool::Select
            && response.hover_pos().is_some_and(|pointer| {
                off_sheet_follow::on_partner_reference(
                    ui.ctx(),
                    state.model,
                    symbols,
                    viewport,
                    pointer,
                )
            }),
        tool: editor.tool,
    };
    ui.ctx().set_cursor_icon(context.cursor());
}

/// Where the full-screen crosshair crosses this frame, when it is chosen
/// (D1 section 5): over the canvas under a mouse, never on touch, and not
/// while a pan is live or armed, whose hand cursors it would hide. A drawing
/// tool's lines cross at the grid point the click lands on, Select's at the
/// pointer. The OS cursor gives way to the lines.
fn full_crosshair_at(
    ui: &Ui,
    response: &egui::Response,
    state: &CanvasFacts<'_>,
    viewport: &viewport::Viewport,
) -> Option<egui::Pos2> {
    if !state.model.preferences.schematic_full_crosshair()
        || !response.hovered()
        || rspice_schematic_editor::view::pointer_target::canvas_touch_mode(ui.ctx())
        || state
            .model
            .preferences
            .canvas_navigation()
            .button_pan_active(ui, response)
        || navigation::primary_pan_modifier_down(ui)
    {
        return None;
    }
    let pointer = response.hover_pos()?;
    ui.ctx().set_cursor_icon(egui::CursorIcon::None);
    Some(
        if state.model.schematic.session.editor.tool.cursor() == egui::CursorIcon::Crosshair {
            let snapped = snap_resolution::resolve_grid_pointer(state.model, viewport, pointer);
            viewport.schematic_to_screen(snapped.snapped_position)
        } else {
            pointer
        },
    )
}

/// Which fit last framed a sheet's view.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fitted {
    /// The sheet's own objects.
    Content,
    /// The drawing sheet's paper.
    Sheet,
}

/// The view as the resize rule compares it. The armed tool's options strip
/// takes its band from the top of the canvas and holds the drawing still by
/// taking the band's height up in the pan, so neither the band nor that pan
/// is a resize or a pan of the reader's: the canvas measures itself with the
/// band, and the camera adds the band back to the pan. Counting the band as a
/// resize moved the drawing out from under the pointer each time the strip
/// came or went, and the click that followed landed beside what it was aimed
/// at.
fn camera(canvas: &CanvasFrame<'_>) -> Camera {
    let editor = &canvas.model.schematic.session.editor;
    let band = f64::from(canvas.design.tool_strip_height);
    (editor.zoom, (editor.pan.0, editor.pan.1 + band))
}

/// A canvas that changes size follows the drawing editors' one rule: a view
/// still as its last fit left it is fitted again, and any other keeps its
/// middle where it was. The view is pinned at the canvas's top-left corner,
/// so keeping the middle moves the pan by half what the canvas grew. Returns
/// the fit the resize asks for; a fit the frame is about to make anyway
/// frames the drawing in the new canvas, so the size is only noted then.
fn follow_the_resize(
    ui: &Ui,
    canvas: &mut CanvasFrame<'_>,
    id: egui::Id,
    available: egui::Rect,
    fitting: bool,
) -> Option<Fitted> {
    let measured = available.size() + egui::vec2(0.0, canvas.design.tool_strip_height);
    match canvas_resized::<Fitted>(ui.ctx(), id, measured, camera(canvas))? {
        _ if fitting => None,
        Resize::FitAgain(fitted) => Some(fitted),
        Resize::KeepMiddle { grew } => {
            let editor = &mut canvas.model.schematic.session.editor;
            editor.pan = (
                editor.pan.0 + f64::from(grew.x) * 0.5,
                editor.pan.1 + f64::from(grew.y) * 0.5,
            );
            None
        }
    }
}

/// The part of the drawing in front that a canvas of `size` shows: where its
/// middle is, and how wide and how high it is, in grid units.
pub fn part_on_canvas(model: &Model, size: (f32, f32)) -> [f32; 4] {
    let editor = &model.schematic.session.editor;
    let unit = editor.zoom * f64::from(model.schematic.document().grid_size.max(1));
    let (width, height) = (f64::from(size.0), f64::from(size.1));
    [
        (width * 0.5 - editor.pan.0) / unit,
        (height * 0.5 - editor.pan.1) / unit,
        width / unit,
        height / unit,
    ]
    .map(|value| value as f32)
}

/// Show all of `part` of the drawing in front, as [`part_on_canvas`] gives
/// it, on a canvas of `size`.
pub fn show_on_canvas(model: &mut Model, part: [f32; 4], size: (f32, f32)) {
    let grid = f64::from(model.schematic.document().grid_size.max(1));
    let [x, y, width, height] = part.map(|value| f64::from(value) * grid);
    let (canvas_width, canvas_height) = (f64::from(size.0), f64::from(size.1));
    let min_zoom = crate::state::SchematicState::zoom_floor_for_sheet(
        model.active_drawing_sheet().geometry.paper.as_tuple(),
        canvas_width,
        canvas_height,
        drawing_sheet::FIT_SCREEN_INSET,
    );
    model.schematic.zoom_to_fit_world_rect(
        (
            x - width * 0.5,
            y - height * 0.5,
            x + width * 0.5,
            y + height * 0.5,
        ),
        canvas_width,
        canvas_height,
        0.0,
        min_zoom,
    );
}

pub fn render_schematic_view(
    ui: &mut Ui,
    canvas: &mut CanvasFrame<'_>,
    symbol_library: Option<&SymbolLibrary>,
) {
    // What the last edit left unnamed is numbered before the next one, which
    // so leaves it its name.
    canvas.model.keep_net_numbers();
    let available = ui.available_rect_before_wrap();
    let mut symbol_context = frame_symbol_context(canvas.model);
    let drawing_sheet = canvas.model.active_drawing_sheet();
    let (canvas_width, canvas_height) = (available.width() as f64, available.height() as f64);
    let min_zoom = crate::state::SchematicState::zoom_floor_for_sheet(
        drawing_sheet.geometry.paper.as_tuple(),
        canvas_width,
        canvas_height,
        drawing_sheet::FIT_SCREEN_INSET,
    );

    // A content fit (a drawing just opened, Fit content) outranks a sheet
    // fit. Either way an empty drawing is framed on its sheet, never left at
    // 100 % on a corner of the paper.
    let editor = &mut canvas.model.schematic.session.editor;
    let mut fit_content = std::mem::take(&mut editor.needs_fit);
    let fit_sheet = std::mem::take(&mut editor.needs_drawing_sheet_fit);
    // The size is noted for the drawing it was shown at: two cells may both
    // have a first sheet, and one of them a strip over its canvas.
    let resize_id = egui::Id::new((
        "rspice.schematic.canvas",
        ui.ctx().viewport_id(),
        canvas.model.workspace.content.active_schematic_reference(),
        canvas.model.active_sheet_id(),
    ));
    let resized = follow_the_resize(ui, canvas, resize_id, available, fit_content || fit_sheet);
    fit_content |= resized == Some(Fitted::Content);
    let follow_sheet = resized == Some(Fitted::Sheet);
    // Each sheet is its own page: a content fit frames the open one's
    // objects, never those the cell view's other sheets hold.
    let content_bounds = (fit_content || follow_sheet)
        .then(|| {
            symbol_context.sheet_content_bounds(canvas.model.schematic.document(), |id| {
                sheet_visibility::object_is_on_active_sheet(&*canvas.model, id)
            })
        })
        .flatten();
    let paper = drawing_sheet.geometry.paper.as_tuple();
    let inset = drawing_sheet::FIT_SCREEN_INSET;
    let schematic = &mut canvas.model.schematic;
    let fitted = match content_bounds {
        Some(bounds) if fit_content => {
            schematic.zoom_to_fit_bounds(bounds, canvas_width, canvas_height, min_zoom);
            Some(Fitted::Content)
        }
        content if follow_sheet => {
            let size = (canvas_width, canvas_height);
            schematic.follow_sheet_fit(paper, content, size, inset, min_zoom);
            Some(Fitted::Sheet)
        }
        _ if fit_content || fit_sheet => {
            schematic.zoom_to_fit_world_rect(paper, canvas_width, canvas_height, inset, min_zoom);
            Some(Fitted::Sheet)
        }
        _ => None,
    };
    if let Some(fitted) = fitted {
        note_fit(ui.ctx(), resize_id, fitted, camera(canvas));
    }
    if let Some(target) = canvas.model.schematic.session.editor.center_request.take() {
        canvas
            .model
            .schematic
            .center_view_on(target, canvas_width, canvas_height);
    }
    if let Some(request) = canvas.model.schematic.session.editor.zoom_request.take() {
        canvas.model.schematic.apply_zoom_request(
            request,
            canvas_width,
            canvas_height,
            navigation::command_zoom_pivot(ui, available),
            drawing_sheet::FIT_SCREEN_INSET,
            min_zoom,
        );
    }

    let response = canvas::interact(ui, available, || {
        canvas.application_modal_open() || canvas.workbench.drawer.is_some()
    });
    if response.clicked() || response.secondary_clicked() || response.drag_started() {
        canvas.design.interaction.schematic_keyboard_focus = None;
        // The Inspector follows the window pressed last.
        canvas.workbench.drawing_takes_inspector();
    }
    ui.advance_cursor_after_rect(available);
    let painter = ui.painter_at(available);

    // Input first, painting second. Pan/zoom and tool edits apply BEFORE
    // the camera is built and the scene is painted — the old order drew
    // last frame's state, so the canvas trailed the cursor by a full
    // frame during pans and drags.
    let canvas_navigation = canvas.model.preferences.canvas_navigation();
    handle_viewport_navigation(
        ui,
        &response,
        available,
        &mut canvas.model.schematic.session.editor.zoom,
        &mut canvas.model.schematic.session.editor.pan,
        min_zoom,
        canvas_navigation,
    );
    edge_pan::edge_pan(
        ui,
        &response,
        available,
        &symbol_context,
        &mut canvas.parts(),
    );
    let sheet = canvas.model.active_sheet_id();
    let editor = &mut canvas.model.schematic.session.editor;
    editor.view_history.observe_on(
        sheet,
        (editor.zoom, editor.pan),
        ui.input(|input| input.time),
    );
    let viewport = viewport_from_camera(
        canvas.model.schematic.session.editor.pan,
        canvas.model.schematic.session.editor.zoom,
        available,
        ui.ctx().pixels_per_point(),
    );
    shelf_drag::start_shelf_drag(ui.ctx(), &mut canvas.parts());
    let shelf_drag = response.dnd_hover_payload::<SchematicShelfDragPayload>();
    // A finger's lift reports the pointer gone in the pass that releases
    // it, so a part carried by touch drops where the finger last was.
    let shelf_drag_position = shelf_drag.as_ref().and_then(|_| {
        ui.ctx()
            .pointer_hover_pos()
            .or_else(|| ui.ctx().pointer_interact_pos())
    });
    let shelf_drag_over_canvas = shelf_drag.is_some() && shelf_drag_position.is_some();
    handle_placement_transform_keys(&response, &mut canvas.parts(), shelf_drag_over_canvas);
    let shelf_drop = shelf_drag
        .as_deref()
        .map(|payload| can_accept_shelf_drop(&canvas.facts(), payload));
    let dropped_payload = response.dnd_release_payload::<SchematicShelfDragPayload>();
    // Keep the pre-interaction route state available to the context-menu
    // layer for diagnostics. Secondary click is exclusively a context-menu
    // gesture; routes commit with Enter or primary double-click.
    let routing_was_active = canvas.model.schematic.session.editor.wire_drawing.active
        || canvas.model.schematic.session.editor.bus_drawing.active
        || !canvas
            .model
            .schematic
            .session
            .editor
            .documentation_shape_drawing
            .points
            .is_empty();
    if let (Some(payload), Some(position)) = (dropped_payload.as_deref(), shelf_drag_position) {
        let drop_position =
            snap_resolution::resolve_grid_pointer(&*canvas.model, &viewport, position)
                .snapped_position;
        match commit_shelf_drop(&mut canvas.parts(), payload, drop_position) {
            // The canvas shows the part where it was dropped.
            ShelfDropOutcome::Placed => {}
            ShelfDropOutcome::ReadOnly => {
                canvas
                    .prompt_warning("The active schematic is read-only; no component was placed.");
            }
            ShelfDropOutcome::RequiresConfiguration => {
                canvas.prompt_warning("A pin needs a name. Use Create pins (Shift+P).");
            }
            // A refusal already said why.
            ShelfDropOutcome::Refused => {}
        }
    } else {
        // A long click over overlapping objects opens the chooser. The
        // chooser takes its keys before the tools see them, and the click
        // that opens or closes it selects nothing on the canvas.
        if canvas.model.schematic.session.editor.tool == crate::state::Tool::Select
            && let Some(position) = pick_chooser::observe_long_click(&response)
        {
            pick_chooser::open_chooser_at(
                ui.ctx(),
                &canvas.facts(),
                position,
                &symbol_context,
                &viewport,
            );
        }
        pick_chooser::show_chooser(ui.ctx(), &mut canvas.parts());
        handle_tool_interactions(
            ui,
            &response,
            &mut canvas.parts(),
            &viewport,
            &symbol_context,
        );
    }
    refresh_symbol_context_after_interactions(canvas.model, &mut symbol_context);
    context_menu::handle_context_menu(
        &response,
        &mut canvas.parts(),
        &viewport,
        routing_was_active,
        &symbol_context,
    );
    handle_keyboard_object_navigation(&response, &mut canvas.parts(), &symbol_context);
    set_canvas_cursor(
        ui,
        &response,
        &canvas.facts(),
        &viewport,
        &symbol_context,
        shelf_drop,
    );
    let crosshair = full_crosshair_at(ui, &response, &canvas.facts(), &viewport);
    refresh_symbol_context_after_interactions(canvas.model, &mut symbol_context);

    // Refresh the frame-coherent canvas cache (culling bounds + hover
    // hit-test index) after interactions may have edited topology.
    canvas.model.schematic.ensure_canvas_cache();
    // The frame that ends an edit has its own work; the next one numbers the
    // nets.
    if canvas.model.net_numbers_due() {
        ui.ctx().request_repaint();
    }
    // The net highlight is read again after an edit, so it lights what is on
    // its net now rather than the wires it covered when it was lit.
    canvas.model.follow_net_highlight();
    // Badges are placed against the wires the canvas cache indexes, so they
    // are refreshed after it.
    let pixels_per_point = painter.pixels_per_point();
    scene::refresh_solved_values(&mut canvas.parts(), viewport.zoom, pixels_per_point);
    drawing_sheet::refresh_overflow_summary(
        &mut canvas.parts(),
        &painter,
        &viewport,
        &symbol_context,
        &drawing_sheet,
    );

    let hover = scene::canvas_hover(
        ui.ctx(),
        available,
        &viewport,
        &canvas.facts(),
        &symbol_context,
    );
    canvas.design.canvas_hover_target =
        hover.filter(|_| canvas.model.schematic.session.editor.tool == crate::state::Tool::Select);
    draw_scene(
        &painter,
        available,
        &viewport,
        &canvas.facts(),
        symbol_library,
        &symbol_context,
        &drawing_sheet,
        hover,
    );
    if let Some(at) = crosshair {
        rspice_schematic_editor::view::preview::draw_full_crosshair(&painter, available, at);
    }
    draw_interaction_previews(
        &painter,
        &response,
        &mut canvas.parts(),
        &viewport,
        &symbol_context,
        symbol_library,
    );
    if dropped_payload.is_none()
        && let (Some(payload), Some(position)) = (shelf_drag.as_deref(), shelf_drag_position)
        && can_accept_shelf_drop(&canvas.facts(), payload)
    {
        draw_shelf_drag_preview(
            &painter,
            &canvas.facts(),
            &viewport,
            payload,
            position,
            symbol_library,
            &symbol_context,
        );
    }
    // Report the cursor position in grid units; the workbench status bar shows it.
    let to_grid_units = |pos: egui::Pos2, model: &Model| {
        let grid = f64::from(model.schematic.document().grid_size.max(1));
        let x = ((f64::from(pos.x - available.min.x)) - model.schematic.session.editor.pan.0)
            / model.schematic.session.editor.zoom
            / grid;
        let y = ((f64::from(pos.y - available.min.y)) - model.schematic.session.editor.pan.1)
            / model.schematic.session.editor.zoom
            / grid;
        (x, y)
    };
    canvas.design.canvas_hover = shelf_drag_position
        .or_else(|| response.hover_pos())
        .map(|cursor| to_grid_units(cursor, &*canvas.model));
    canvas.design.canvas_view_center = Some(to_grid_units(available.center(), &*canvas.model));
    canvas.design.canvas_size = Some(available.size().into());

    let shortcut_platform = crate::workbench::app_state::runtime_command_platform(ui.ctx());
    let operating_system = ui.ctx().os();
    let shortcuts = schematic_accessibility_shortcuts(
        &*canvas.model,
        canvas.commands,
        shortcut_platform,
        operating_system,
    );
    canvas::finish(
        ui,
        &response,
        available,
        &canvas_accessibility_view(&canvas.facts()),
        &shortcuts,
    );
    crate::workbench::app_state::report_engineering_canvas_focus(
        &response,
        canvas.model.workspace.content.active_view_type(),
        &canvas.model.workspace.content.active_key(),
    );
    // After the canvas has claimed the keyboard for the double-click that
    // opened it, so the entry takes the keyboard back.
    text_entry::show(ui.ctx(), &mut canvas.parts());
    part_sweep::show(ui.ctx(), &mut canvas.parts(), &viewport, &symbol_context);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        Cell, ComponentType, Library, LibraryCellInstance, Point, PortDirection, PortSpec,
        SchematicState, SymbolDocument, SymbolPin, View, ViewType,
    };
    use crate::workbench::design::test_host::DesignTestHost;

    fn port(name: &str, direction: PortDirection) -> PortSpec {
        PortSpec {
            name: name.to_owned(),
            direction,
        }
    }

    fn state_with_probed_wire() -> DesignTestHost {
        let mut state = DesignTestHost::default();
        let a = Point::new(0, 0);
        let b = Point::new(40, 0);
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(crate::state::Wire::new(1, vec![a, b]));
        state.model.simulation.source.cross_probe.update(
            state.model.workspace.content.active_view.clone(),
            std::collections::HashMap::from([(a, "OUT".to_owned()), (b, "OUT".to_owned())]),
            std::collections::HashMap::from([("OUT".to_owned(), vec![a, b])]),
            std::collections::HashMap::new(),
            state.model.schematic.topology_version(),
        );
        state
    }

    #[test]
    fn a_result_from_a_different_drawing_never_selects_stale_geometry() {
        let mut state = state_with_probed_wire();
        // Any structural edit invalidates the retained point map.
        state.model.schematic.bump_topology_version();

        let error = state
            .model
            .select_signal_conductor("V(out)")
            .expect_err("the map is no longer current");

        assert_eq!(error, LocateSignalError::NoCurrentMap);
        assert!(state.model.schematic.session.editor.selection.is_empty());
    }

    #[test]
    fn a_scoped_trace_name_locates_the_conductor_by_its_leaf() {
        use rspice_simulation::netlist_gen::{MasterCrossProbe, SheetNetGeometry};

        let mut state = DesignTestHost::default();
        let top = state.model.workspace.content.active_view.clone();
        let amp = crate::state::CellViewRef::new("user", "amp", "schematic");
        state
            .model
            .workspace
            .descend_into("X1".to_owned(), amp.clone(), ViewType::Schematic);
        let a = Point::new(0, 0);
        let b = Point::new(40, 0);
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(crate::state::Wire::new(1, vec![a, b]));
        // The run read the block's own drawing beside the root's.
        let topology = state.model.schematic.topology_version();
        state.model.simulation.source.cross_probe.install(
            top,
            std::collections::HashMap::new(),
            topology,
            vec![MasterCrossProbe {
                reference: amp,
                sheets: std::collections::HashMap::from([(
                    None,
                    SheetNetGeometry {
                        point_to_net: std::collections::HashMap::from([
                            (a, "OUT".to_owned()),
                            (b, "OUT".to_owned()),
                        ]),
                        net_to_points: std::collections::HashMap::from([(
                            "OUT".to_owned(),
                            vec![a, b],
                        )]),
                        net_segments: std::collections::HashMap::new(),
                    },
                )]),
                topology_version: topology,
            }],
        );

        let net = state
            .model
            .select_signal_conductor("V(x1.out)")
            .expect("the leaf is on this sheet");

        assert_eq!(net, "OUT");
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .selection
                .wires
                .contains(&1)
        );
    }

    #[test]
    fn a_signal_read_in_another_instance_never_selects_a_same_named_conductor() {
        let mut state = state_with_probed_wire();

        let error = state
            .model
            .select_signal_conductor("V(x1.out)")
            .expect_err("this tab is editing the design root");

        assert_eq!(error, LocateSignalError::OtherOccurrence("/x1".to_owned()));
        assert!(error.message("V(x1.out)").contains("/x1"));
        assert!(state.model.schematic.session.editor.selection.is_empty());
    }

    /// Locate on a later sheet selects the conductor that sheet draws and
    /// centres where it draws it; a net drawn only on the other sheet brings
    /// that sheet forward and selects its own wire, never the one that
    /// shares its coordinates on the sheet that was in view.
    #[test]
    fn locate_on_a_later_sheet_reads_that_sheets_own_geometry() {
        let mut state = frame_cost::two_sheet_operating_point(true);

        let net = state
            .model
            .select_signal_conductor("V(bias)")
            .expect("Sheet 2 draws BIAS");
        assert_eq!(net, "BIAS");
        let editor = &state.model.schematic.session.editor;
        assert_eq!(
            editor.selection.wires.iter().copied().collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(editor.center_request, Some(Point::new(100, 0)));

        // A net drawn only on another sheet brings that sheet forward and is
        // selected there, as Show on schematic from Results asks.
        let sheet_two = state.model.active_sheet_id();
        let net = state
            .model
            .select_signal_conductor("V(vout)")
            .expect("Sheet 1 draws VOUT");
        assert_eq!(net, "VOUT");
        assert_ne!(state.model.active_sheet_id(), sheet_two);
        assert_eq!(
            state
                .model
                .sheet_name(state.model.active_sheet_id().expect("a sheet")),
            "Sheet 1"
        );
        let editor = &state.model.schematic.session.editor;
        assert_eq!(
            editor.selection.wires.iter().copied().collect::<Vec<_>>(),
            vec![1],
            "only the wire Sheet 1 draws is selected"
        );
    }

    #[test]
    fn second_refresh_resolves_cell_added_after_initial_interaction_refresh() {
        let mut state = DesignTestHost::default();
        let mut library = Library::new("work");
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        let mut symbol_view = View::new("symbol", ViewType::Symbol);
        SymbolDocument {
            pins: vec![SymbolPin::new(
                "OUT",
                PortDirection::Out,
                Some(Point::new(40, 0)),
            )],
            ..SymbolDocument::default()
        }
        .store_in_view(&mut symbol_view)
        .expect("symbol stores");
        cell.add_view(symbol_view);
        library.add_cell(cell);
        state.model.library_manager.add_library(library);

        let mut context = frame_symbol_context(&mut state.model);
        assert!(!refresh_symbol_context_after_interactions(
            &mut state.model,
            &mut context,
        ));

        // The context-menu pass runs after the tool-interaction refresh. A
        // duplicate/place action can therefore mutate topology between the
        // first refresh and painting.
        let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
        binding.bind_interface(&[port("OUT", PortDirection::Out)]);
        let id = state
            .model
            .schematic
            .add_library_cell_component(Point::new(100, 50), binding);

        let refreshed = refresh_symbol_context_after_interactions(&mut state.model, &mut context);
        let component = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("component placed");

        assert!(refreshed);
        assert!(context.resolved_symbol(component).is_some());
        let mut generated_preview = component.clone();
        generated_preview.id = u64::MAX;
        assert!(
            context.resolved_symbol(&generated_preview).is_some(),
            "generated array members resolve authored symbols by immutable binding"
        );
    }

    /// A library holding authored masters `amp` and `buf`, whose output pins
    /// sit at different offsets, and one placed instance of `amp`.
    fn state_with_amp_instance() -> (DesignTestHost, u64) {
        let mut state = DesignTestHost::default();
        let mut library = Library::new("work");
        for (master, reach) in [("amp", 40), ("buf", 60)] {
            let mut cell = Cell::new(master);
            cell.add_view(View::new("schematic", ViewType::Schematic));
            let mut symbol_view = View::new("symbol", ViewType::Symbol);
            SymbolDocument {
                pins: vec![SymbolPin::new(
                    "OUT",
                    PortDirection::Out,
                    Some(Point::new(reach, 0)),
                )],
                ..SymbolDocument::default()
            }
            .store_in_view(&mut symbol_view)
            .expect("symbol stores");
            cell.add_view(symbol_view);
            library.add_cell(cell);
        }
        state.model.library_manager.add_library(library);
        let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
        binding.bind_interface(&[port("OUT", PortDirection::Out)]);
        let id = state
            .model
            .schematic
            .add_library_cell_component(Point::new(100, 50), binding);
        (state, id)
    }

    #[test]
    fn a_steady_frame_resolves_no_symbol() {
        let (mut state, _) = state_with_amp_instance();
        let first = frame_symbol_context(&mut state.model);
        let second = frame_symbol_context(&mut state.model);
        assert!(Arc::ptr_eq(&first, &second));
    }

    /// Each input the resolved symbols depend on, changed on its own, makes
    /// the next frame resolve afresh. The binding is changed without a
    /// topology bump, so it is the content comparison that catches it.
    #[test]
    fn every_symbol_input_resolves_the_frame_context_afresh() {
        let (mut state, id) = state_with_amp_instance();
        let refreshed = |state: &mut DesignTestHost, change: &dyn Fn(&mut DesignTestHost)| {
            let before = frame_symbol_context(&mut state.model);
            change(state);
            let after = frame_symbol_context(&mut state.model);
            !Arc::ptr_eq(&before, &after)
        };

        assert!(refreshed(&mut state, &|state| {
            state
                .model
                .library_manager
                .add_library(Library::new("other"));
        }));
        assert!(refreshed(&mut state, &|state| {
            state.model.workspace.insert_schematic_editor(
                "work/amp/schematic".to_owned(),
                SchematicState::default(),
            );
        }));
        assert!(refreshed(&mut state, &|state| {
            state.model.schematic.bump_topology_version();
        }));
        assert!(refreshed(&mut state, &|state| {
            let mut binding = LibraryCellInstance::new("work", "buf", "schematic");
            binding.bind_interface(&[port("OUT", PortDirection::Out)]);
            state.model.schematic.session.editor.pending_library_cell = Some(
                rspice_schematic_editor::session::placement::PendingLibraryCellPlacement::new(
                    binding,
                    crate::workbench::app::schematic_editor_request_source(state),
                ),
            );
        }));

        let terminals = |state: &mut DesignTestHost| {
            let context = frame_symbol_context(&mut state.model);
            let component = state
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == id)
                .expect("instance placed");
            context.terminal_points(component)
        };
        let amp = terminals(&mut state);
        let topology = state.model.schematic.topology_version();
        assert!(refreshed(&mut state, &|state| {
            let component = state
                .model
                .schematic
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == id)
                .expect("instance placed");
            component.library_cell.as_mut().expect("bound").cell = "buf".to_owned();
        }));
        assert_eq!(state.model.schematic.topology_version(), topology);
        assert_ne!(
            terminals(&mut state),
            amp,
            "the rebound instance resolves its new master's pins"
        );
    }

    #[test]
    fn symbol_context_does_not_accept_an_interface_generated_substitute() {
        let mut state = DesignTestHost::default();
        let mut binding = LibraryCellInstance::new("missing", "amp", "schematic");
        binding.bind_interface(&[
            port("IN", PortDirection::In),
            port("OUT", PortDirection::Out),
        ]);
        let id = state
            .model
            .schematic
            .add_library_cell_component(Point::origin(), binding);

        let context = schematic_symbol_context(&state);
        let component = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("component placed");

        assert!(context.resolved_symbol(component).is_none());
    }

    #[test]
    fn symbol_context_revision_tracks_library_and_schematic_interface_sources() {
        let mut state = DesignTestHost::default();
        let baseline = symbol_context_revision(&state);

        state
            .model
            .library_manager
            .add_library(Library::new("work"));
        let library_changed = symbol_context_revision(&state);
        assert_ne!(library_changed, baseline);

        state
            .model
            .workspace
            .insert_schematic_editor("work/amp/schematic".to_owned(), SchematicState::default());
        state
            .model
            .workspace
            .schematic_editor_mut("work/amp/schematic")
            .unwrap()
            .editor
            .add_component(ComponentType::Port, Point::origin());
        assert_ne!(symbol_context_revision(&state), library_changed);
    }
}
