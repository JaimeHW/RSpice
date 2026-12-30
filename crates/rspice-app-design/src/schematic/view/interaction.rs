//! Canvas pointer and keyboard interaction.
//!
//! Resolves what is under the pointer, then dispatches to the operation the
//! armed tool implies. Hit resolution is ordered — a terminal beats a wire
//! vertex, which beats the wire body — so a click near a junction does what
//! the designer meant.

use egui::{Response, Ui};

use crate::state::{
    ComponentType, OccurrenceProbeSpelling, Point, SavedOutput, SavedOutputCompatibility,
    SavedOutputKind, SavedOutputOrigin, SchematicNetHighlighting, SchematicProbe, Tool, ViewType,
};
use crate::workbench::app::schematic::stale_arm::{BUS_TAP, LIBRARY_CELL, NOTE, SHAPE};
use crate::workbench::app_state::Model;
use rspice_design::connectivity::summary::{DesignNet, projection_nets};
use rspice_design::schematic::label_position::InstanceText;
use rspice_schematic_editor::view::documentation_shape_input::{
    self, ShapeInputAction, ShapeInputRequest, ShapeInputTransition, ShapeInputView,
};

use super::SchematicSymbolContext;
use super::array_interaction::handle_armed_array_selection;
use super::bus_interaction::{BusTapCandidateError, resolve_bus_tap_candidate_on_active_sheet};
use super::move_interaction::handle_armed_move_selection;
use super::navigation::primary_pan_gesture_active;
use super::parts::CanvasParts;
use super::requests::{DifferencePlot, PlotProbedDifference, PlotProbedTrace, ProbePlot};
use super::selection_drag::handle_select_dragging;
use super::sheet_visibility::{
    finish_wire_on_active_sheet, off_active_sheet, with_active_wire_topology_in,
};
use super::snap_resolution::resolve_grid_pointer;
use super::stretch_interaction::handle_armed_stretch_selection;
use super::viewport::Viewport;
use crate::workbench::slots::DesignState;
use rspice_schematic_editor::view::design_view::DesignView;
use rspice_schematic_editor::view::drawing::probe_flag_name;
use rspice_schematic_editor::view::scene::{normalized_probe_expression, place_probe_flag};
use rspice_schematic_editor::view::tool_input::{ToolInput, ToolPointerAction, ToolPointerView};
use rspice_simulation_contract::output_policy::OutputSelectionMode;
use rspice_simulation_contract::save_blocks::{BlockAt, keeps_block, rule_in_force};

mod name_pick;
mod pin_placement;
mod pointer_target;
use pin_placement::place_pending_port;
use pointer_target::pointer_target_with_filter;
pub(super) use pointer_target::{PointerHit, PointerTarget, pointer_target};

pub fn handle_tool_interactions(
    ui: &Ui,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) {
    if state.reconcile_schematic_drag(ui.ctx(), false) {
        return;
    }
    if state.reconcile_conductor_route(ui.ctx()) {
        return;
    }
    state.model.retain_selection_on_active_sheet();
    // The cursor carries the armed stimulus as it is now, so the ghost and
    // the click both take its current type.
    crate::workbench::app::actions::stimulus_placement::follow_armed_stimulus(state.model);
    if super::selection_drag::pinch_holds_canvas(ui.ctx(), state)
        || primary_pan_gesture_active(ui, response)
    {
        return;
    }
    // A pick another workspace armed owns the next click, whatever the tool.
    if name_pick::handle_armed_pick(ui, response, state, viewport, symbol_context) {
        return;
    }
    // The armed zoom box owns the next primary drag, whatever the tool.
    if state.model.schematic.session.editor.zoom_box.armed {
        super::zoom_box::handle_zoom_box(ui, response, state, viewport);
        return;
    }
    let grid_size = state.model.schematic.document().grid_size;
    let current_tool = state.model.schematic.session.editor.tool;
    // A floating copy owns the canvas until it lands; a tool chosen since
    // it began is the next command, and the copy is let go.
    if state.design.floating_paste.is_some() && current_tool != Tool::Select {
        crate::workbench::app::cancel_floating_paste_in(
            &mut state.design.floating_paste,
            state.workbench,
        );
    }
    if super::floating_paste::handle_floating_paste(ui, response, state, viewport) {
        return;
    }
    if state.design.move_selection.armed && current_tool != Tool::MoveSelection {
        state.design.move_selection.close();
        // The pointer event that exposed an inconsistent tool/draft pair belongs
        // to neither workflow. Do not hand it to Select after cancelling the
        // transactional move or the same gesture could mutate geometry through
        // the legacy direct-drag path.
        return;
    } else if current_tool == Tool::MoveSelection && !state.design.move_selection.armed {
        state.model.schematic.cancel_tool();
        return;
    } else if state.design.stretch_selection.armed && current_tool != Tool::StretchSelection {
        state.design.stretch_selection.close();
        return;
    } else if current_tool == Tool::StretchSelection && !state.design.stretch_selection.armed {
        state.model.schematic.cancel_tool();
        return;
    } else if state.design.array_selection.armed && current_tool != Tool::ArraySelection {
        state.design.array_selection.close();
        return;
    } else if current_tool == Tool::ArraySelection && !state.design.array_selection.armed {
        state.model.schematic.cancel_tool();
        return;
    }
    let input = ToolInput::read(
        ui,
        response,
        current_tool,
        state.model.schematic.session.editor.wire_drawing.active
            || state.model.schematic.session.editor.bus_drawing.active,
    );
    if input.finish_route {
        finish_active_route(ui, state);
        return;
    }
    if input.flip_route_corner {
        flip_route_corner(state);
        return;
    }
    if input.remove_route_point {
        if current_tool == Tool::Bus {
            state
                .model
                .schematic
                .session
                .editor
                .bus_drawing
                .remove_last_point();
        } else {
            state.model.schematic.retract_wire();
        }
        return;
    }

    if current_tool == Tool::DocumentationShape
        && let Some(transition) = documentation_shape_input::pointer_motion(
            ui,
            response,
            viewport,
            shape_input_view(state),
        )
    {
        let request = capture_shape_input(state, transition);
        apply_shape_input(state, request);
    }
    if current_tool == Tool::DocumentationShape
        && let Some(transition) =
            documentation_shape_input::pointer_drag(ui, response, viewport, shape_input_view(state))
    {
        let request = capture_shape_input(state, transition);
        apply_shape_input(state, request);
    }

    if matches!(current_tool, Tool::Select) {
        handle_select_dragging(ui, response, state, viewport, symbol_context);
    } else if current_tool == Tool::MoveSelection {
        handle_armed_move_selection(ui, response, state, viewport, symbol_context);
    } else if current_tool == Tool::StretchSelection {
        handle_armed_stretch_selection(ui, response, state, viewport, symbol_context);
    } else if current_tool == Tool::ArraySelection {
        handle_armed_array_selection(ui, response, state, viewport, grid_size, symbol_context);
    }

    // A Probe-tool drag from one net to another probes the voltage between
    // them; it owns the pointer until it is let go.
    if current_tool == Tool::Probe
        && super::difference_probe::follow_drag(ui, response, state, viewport, symbol_context)
    {
        return;
    }

    if let Some(pos) = input.shape_double_click {
        let position = resolve_grid_pointer(state.model, viewport, pos).snapped_position;
        handle_documentation_shape_click(state, position, true);
    }

    if let Some(pos) = input.primary_click
        && let Some(action) =
            tool_pointer_view(state).action(current_tool, viewport, symbol_context, pos)
    {
        match action {
            ToolPointerAction::ReadOnly => {
                state.deny_read_only_edit();
            }
            ToolPointerAction::Place(component_type, position) => {
                place_component(state, component_type, position);
            }
            ToolPointerAction::Wire {
                position,
                ends_route,
            } => match position {
                Some(wire_pos) if state.model.schematic.session.editor.wire_drawing.active => {
                    state.model.schematic.extend_wire(wire_pos);
                    if ends_route {
                        let _ = finish_wire_on_active_sheet(state.model);
                    }
                }
                Some(wire_pos) => state.start_canvas_wire(ui.ctx(), wire_pos),
                None => report_unrepresentable_conductor_attachment(state),
            },
            ToolPointerAction::Bus {
                position: bus_pos,
                joins,
            } => {
                if state.model.schematic.session.editor.bus_drawing.active {
                    state.model.schematic.extend_bus(bus_pos);
                    if let Some(bus_id) = joins {
                        finish_bus_on(state, bus_id);
                    }
                } else {
                    // The bus takes the name the Bus strip holds.
                    match state.model.schematic.session.editor.bus_drawing.named() {
                        Ok(declaration) => {
                            if let Err(error) =
                                state.start_canvas_bus(ui.ctx(), bus_pos, declaration)
                            {
                                state.prompt_warning(format!("Bus not started: {error}"));
                            }
                        }
                        Err(error) => {
                            state.prompt_warning(format!("Bus not started: Name: {error}."))
                        }
                    }
                }
            }
            ToolPointerAction::BusTap { position, radius } => {
                handle_bus_tap_click(state, position, radius);
            }
            ToolPointerAction::Junction(position) => handle_junction_click(state, position),
            ToolPointerAction::DesignNote(position) => place_pending_design_note(state, position),
            ToolPointerAction::DocumentationShape(position) => {
                handle_documentation_shape_click(state, position, false);
            }
            ToolPointerAction::Select(query) => {
                handle_select_click(
                    ui,
                    state,
                    query.hit,
                    query.radius,
                    symbol_context,
                    viewport,
                    query.position,
                );
            }
            ToolPointerAction::Probe(position) => probe_click(
                state,
                position,
                symbol_context,
                click_modifiers(ui),
                response.double_clicked_by(egui::PointerButton::Primary),
            ),
            ToolPointerAction::NoConnect { position, radius } => {
                super::no_connect::handle_no_connect_click(state, position, radius, symbol_context);
            }
            // The armed tool determines whether the naming transaction makes
            // a local label or an off-sheet connector at this shared anchor.
            ToolPointerAction::NetLabel(anchor) => {
                handle_net_label_click(ui.ctx(), state, symbol_context, current_tool, anchor);
            }
        }
    }

    if let Some(pos) = input.select_double_click {
        let query = tool_pointer_view(state).selection_query(viewport, pos);
        let hit = query.hit;
        let hit_radius = query.radius;
        let target = pointer_target(
            state,
            hit,
            hit_radius,
            symbol_context,
            ui.ctx(),
            viewport,
            pos,
        );
        let canvas_is_empty_at_pointer = target.is_none()
            && pointer_target_with_filter(
                state,
                hit,
                hit_radius,
                symbol_context,
                ui.ctx(),
                viewport,
                pos,
                crate::state::SchematicSelectionFilter::default(),
            )
            .is_none();
        // The title block is the sheet's form: a double-click on it puts the
        // cursor in the sheet's Title, as KiCad's opens its page settings.
        let on_title_block = canvas_is_empty_at_pointer
            && super::drawing_sheet::editable_title_block_under(
                &state.facts(),
                &state.model.active_drawing_sheet(),
                viewport,
                pos,
            )
            .is_some();
        // A double-click on a part's name or value edits that text where it
        // stands.
        let text = match target {
            Some(PointerTarget::Component(id)) => super::text_entry::editable_text_at(
                state,
                symbol_context,
                viewport,
                ui.ctx(),
                pos,
                id,
            )
            .map(|text| (id, text)),
            _ => None,
        };
        let action = if on_title_block {
            SelectDoubleClickAction::EditSheetTitle
        } else if let Some((id, text)) = text {
            SelectDoubleClickAction::EditText(id, text)
        } else {
            select_double_click_action(state, target, canvas_is_empty_at_pointer)
        };
        match action {
            SelectDoubleClickAction::Descend(id) => {
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .selection
                    .select_only_component(id);
                state.open_selected_instance_master();
            }
            SelectDoubleClickAction::OpenVerilogA(id) => {
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .selection
                    .select_only_component(id);
                let _ = state.open_veriloga_source_for_component(id);
            }
            SelectDoubleClickAction::OpenProperties => {
                open_object_properties(
                    state,
                    hit,
                    hit_radius,
                    symbol_context,
                    ui.ctx(),
                    viewport,
                    pos,
                );
            }
            SelectDoubleClickAction::ShowNet(target) => show_conductor_net(state, target),
            SelectDoubleClickAction::EditText(id, InstanceText::Value)
                if super::part_sweep::swept_texts(state.model).contains_key(&id) =>
            {
                let selection = &mut state.model.schematic.session.editor.selection;
                selection.select_only_component(id);
                super::part_sweep::open(state, id, None);
            }
            SelectDoubleClickAction::EditText(id, text) => {
                let selection = &mut state.model.schematic.session.editor.selection;
                selection.select_only_component(id);
                if let Some(part) = state
                    .model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .find(|part| part.id == id)
                    .cloned()
                {
                    super::text_entry::open(state, &part, text, pos);
                }
            }
            SelectDoubleClickAction::EditSheetTitle => super::context_menu::show_sheet_properties(
                state,
                Some(crate::state::DrawingSheetTitleFieldId::SheetTitle),
            ),
            SelectDoubleClickAction::Ascend => state.ascend_workspace_level(),
            SelectDoubleClickAction::None => {}
        }
    }

    if state.model.schematic.session.editor.tool == Tool::DocumentationShape && response.has_focus()
    {
        handle_documentation_shape_keyboard(ui, response, state, viewport, grid_size);
    }
}

fn tool_pointer_view<'a>(state: &'a CanvasParts<'_>) -> ToolPointerView<'a> {
    ToolPointerView {
        design: state.design_view(),
        snap_engine: &state.model.schematic.session.editor.snap_engine,
        can_edit: !state.schematic_edit_read_only(),
    }
}

fn finish_active_route(ui: &Ui, state: &mut CanvasParts<'_>) -> bool {
    if state.reconcile_conductor_route(ui.ctx()) {
        return false;
    }
    if state.model.schematic.session.editor.wire_drawing.active {
        return finish_wire_on_active_sheet(state.model).is_some();
    }
    if state.model.schematic.session.editor.bus_drawing.active {
        return match state.model.schematic.finish_bus() {
            Ok(bus) => bus.is_some(),
            Err(error) => {
                state.prompt_warning(format!("Bus not committed: {error}"));
                false
            }
        };
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectDoubleClickAction {
    Descend(u64),
    OpenVerilogA(u64),
    OpenProperties,
    /// Show the net of a wire or junction in the inspector.
    ShowNet(PointerTarget),
    /// Edit a part's name or value where it stands.
    EditText(u64, InstanceText),
    EditSheetTitle,
    Ascend,
    None,
}

fn select_double_click_action(
    state: &CanvasParts<'_>,
    target: Option<PointerTarget>,
    canvas_is_empty_at_pointer: bool,
) -> SelectDoubleClickAction {
    match target {
        Some(PointerTarget::Component(id))
            if state.hierarchy_master_for_component(id).is_some() =>
        {
            SelectDoubleClickAction::Descend(id)
        }
        Some(PointerTarget::Component(id)) if state.veriloga_source_for_component(id).is_some() => {
            SelectDoubleClickAction::OpenVerilogA(id)
        }
        Some(target @ (PointerTarget::Wire(_) | PointerTarget::Junction(_))) => {
            SelectDoubleClickAction::ShowNet(target)
        }
        Some(_) => SelectDoubleClickAction::OpenProperties,
        // Ascend belongs to the document under the pointer, so the depth read
        // is the open document's own occurrence rather than the session-global
        // breadcrumb, which describes whichever document was activated last.
        None if canvas_is_empty_at_pointer
            && state.model.workspace.content.occurrence_depth() > 1 =>
        {
            SelectDoubleClickAction::Ascend
        }
        None => SelectDoubleClickAction::None,
    }
}

fn handle_bus_tap_click(state: &mut CanvasParts<'_>, requested: Point, hit_radius: i32) {
    if state.schematic_edit_read_only() {
        state.deny_read_only_edit();
        state.model.schematic.cancel_tool();
        return;
    }
    let Some(placement) = state
        .model
        .schematic
        .session
        .editor
        .pending_bus_tap
        .as_ref()
    else {
        report_bus_candidate_error(state, BusTapCandidateError::MissingConfiguration);
        return;
    };
    let current = super::requests::editor_request_source(state);
    if state.model.schematic.session.editor.tool != Tool::BusTap
        || !placement.authority.matches(&current)
    {
        // A tap started on another drawing stops, and a notice says why.
        let armed = placement.authority.source();
        let notice = BUS_TAP.stopped_elsewhere(Some(armed), &current, state.model);
        state.model.report_warning("Bus tap not placed", notice);
        state.model.schematic.cancel_tool();
        return;
    }
    let candidate = match resolve_bus_tap_candidate_on_active_sheet(state, requested, hit_radius) {
        Ok(candidate) => candidate,
        Err(error) => {
            report_bus_candidate_error(state, error);
            return;
        }
    };
    let pending = placement.configuration.clone();
    let configured = crate::state::PendingBusTap {
        orientation: candidate.orientation,
        ..pending.clone()
    };
    match state.model.schematic.place_configured_bus_tap(
        candidate.bus_id,
        candidate.bus_point,
        candidate.connection_point,
        &configured,
    ) {
        Ok(_) => {
            // One bit taps the next on the following click, so a bus is
            // fanned out one click per bit; a range stays armed as it is.
            let following = pending.following();
            let mut message = match &following {
                Some(next) => format!(
                    "Placed tap {}. The next click taps {}.",
                    pending.slice, next.slice
                ),
                None if pending.slice.is_scalar() => format!(
                    "Placed tap {}, the last bit of {}.",
                    pending.slice, pending.bus_declaration
                ),
                None => format!("Placed tap {}.", pending.slice),
            };
            if !candidate.connected {
                message.push_str(" Draw a wire from its open end.");
            }
            match following {
                Some(next) => {
                    if let Some(placement) = state
                        .model
                        .schematic
                        .session
                        .editor
                        .pending_bus_tap
                        .as_mut()
                    {
                        placement.configuration = next;
                    }
                }
                None if pending.slice.is_scalar() => state.model.schematic.cancel_tool(),
                None => {}
            }
            state.prompt(message);
        }
        Err(error) => state
            .model
            .report_failure("Bus tap not placed", notice_sentence(&error.to_string())),
    }
}

/// End a live bus route on the bus `bus_id` it reached, as a wire route ends
/// on the conductor it reaches. A route drawn without a name takes the name
/// of the bus it joins, since buses drawn touching are one connection.
fn finish_bus_on(state: &mut CanvasParts<'_>, bus_id: u64) {
    if state
        .model
        .schematic
        .session
        .editor
        .bus_drawing
        .declaration
        .is_none()
    {
        let joined = state
            .model
            .schematic
            .document()
            .buses
            .iter()
            .find(|bus| bus.id == bus_id)
            .and_then(|bus| bus.declaration.clone());
        state.model.schematic.session.editor.bus_drawing.declaration = joined;
    }
    if let Err(error) = state.model.schematic.finish_bus() {
        state.prompt_warning(format!("Bus not committed: {error}"));
    }
}

fn report_bus_candidate_error(state: &mut CanvasParts<'_>, error: BusTapCandidateError) {
    state.prompt_warning(error.message());
}

fn report_unrepresentable_conductor_attachment(state: &mut CanvasParts<'_>) {
    state.refuse_at_pointer(
        "No schematic point can be attached to that conductor; the wire was not started.",
    );
}

/// A Label or Off-sheet connector click at `anchor`. A label is always on a
/// signal: a click that misses every wire, bus and pin end places nothing and
/// says what to click. A supply rail armed from the shelf is a symbol a wire
/// is drawn to afterwards, so it stands on the bare sheet. On a signal the
/// next name of an armed sequence goes down at once; otherwise the name
/// entry opens there.
fn handle_net_label_click(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    symbol_context: &SchematicSymbolContext,
    tool: Tool,
    anchor: Point,
) {
    let dialog_modal_open = state.dialog_modal_open();
    let supply = state
        .model
        .schematic
        .session
        .editor
        .pending_net_label_sequence
        .as_ref()
        .is_some_and(|sequence| sequence.kind.supply_glyph().is_some());
    if !supply
        && !state
            .design_view()
            .names_a_signal_at(symbol_context, anchor)
    {
        state.prompt_warning(if tool == Tool::OffSheetConnector {
            "Nothing placed: click a wire, a bus or a pin to carry it to another sheet."
        } else {
            "Nothing placed: click a wire, a bus or a pin to name it."
        });
    } else if label_anchor_on_unmarked_crossing(state, anchor) {
        refuse_label_on_unmarked_crossing(ctx, state, anchor);
    } else if !crate::workbench::app::place_sequenced_net_label_in(
        state.model,
        state.workbench,
        dialog_modal_open,
        anchor,
    ) {
        crate::workbench::app::open_net_label_placement_in(
            &mut state.design.net_label_placement,
            state.model,
            state.workbench,
            dialog_modal_open,
            anchor,
        );
    }
}

/// Whether a label dropped at `anchor` would sit exactly where two of this
/// sheet's wires cross with no junction, naming neither of them.
fn label_anchor_on_unmarked_crossing(state: &CanvasParts<'_>, anchor: Point) -> bool {
    let document = state.model.schematic.document();
    let wires = state
        .design_view()
        .objects_on_active_sheet(&document.wires, |wire| wire.id);
    let junctions = state
        .design_view()
        .objects_on_active_sheet(&document.junctions, |junction| junction.id);
    rspice_design::schematic::junction_edit::CrossingIndex::new(&wires, &junctions)
        .is_unmarked_crossing(anchor)
}

fn refuse_label_on_unmarked_crossing(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    anchor: Point,
) {
    let crossing = match nets_through(state, anchor).as_slice() {
        [first, second] => format!("{first} and {second} cross"),
        _ => "two wires cross".to_owned(),
    };
    let message = format!(
        "A label here would sit where {crossing} with no junction, and would join neither. \
         Place a junction there to join the wires, or drop the label onto one wire."
    );
    // The toast is the answer: the label the user dropped is not there, and
    // the reason is longer than the status bar holds.
    state
        .workbench
        .toasts
        .warn_with_title(ctx, "Label not placed", message);
}

/// "/" while routing: the bend of the route flips between horizontal first
/// and vertical first, for wires and buses alike, live on the route being
/// drawn. The choice is the one Grid, snap and routing sets, so it lasts.
pub(super) fn flip_route_corner(state: &mut CanvasParts<'_>) {
    use crate::state::WireRoutingMode;

    let flipped = match state
        .model
        .schematic
        .session
        .editor
        .wire_drawing
        .routing_mode
    {
        WireRoutingMode::HorizontalFirst => WireRoutingMode::VerticalFirst,
        WireRoutingMode::VerticalFirst => WireRoutingMode::HorizontalFirst,
        WireRoutingMode::FortyFiveDegree | WireRoutingMode::Diagonal => {
            state.prompt_warning(
                "Only a square bend flips. Choose Horizontal first or Vertical first in Grid, snap and routing.",
            );
            return;
        }
    };
    state
        .design
        .set_routing_mode(&mut state.model.schematic, flipped);
    state.prompt(if flipped == WireRoutingMode::VerticalFirst {
        "Routing: vertical first."
    } else {
        "Routing: horizontal first."
    });
}

/// A placed part whose pin lands inside one of this sheet's wires is
/// connected there: the wire splits so the pin owns a vertex and the wire
/// follows the part. The dots any join earns, inside a wire, at a wire's
/// end or on another pin, are placed under the document's junction policy,
/// and a label a pin lands on turns to read away from the part, as it does
/// when the same part is pasted there. Called inside the placement's undo
/// step, so one undo takes back the part, the split and the turn.
pub(super) fn connect_pins_inside_wires(
    workspace: &crate::state::ProjectWorkspace,
    schematic: &mut crate::state::SchematicState,
    component: u64,
    symbols: &SchematicSymbolContext,
) {
    with_active_wire_topology_in(workspace, schematic, |schematic, scope| {
        let placed = std::collections::HashSet::from([component]);
        schematic.split_wires_under_pins(
            &placed,
            &std::collections::HashSet::new(),
            |component| symbols.terminal_points(component),
            scope,
        );
        // A pin dropped onto a wire's end or onto another pin joins them
        // with no wire to split, and can still make a point where three
        // conductor ends meet: the dots follow the drawing either way.
        if schematic.session.editor.automatic_junctions {
            schematic.update_wire_junctions(scope);
        }
    });
    schematic.follow_net_labels_to_attachment(off_active_sheet(workspace), |part| {
        symbols.resolved_symbol(part)
    });
}

/// Where a part of `kind` set down at `at`, turned as the ghost is, stands.
pub(super) fn held_place(
    schematic: &crate::state::SchematicState,
    kind: ComponentType,
    at: Point,
) -> Point {
    let editor = &schematic.session.editor;
    crate::state::Component::held_at(kind, at, editor.preview_rotation, editor.preview_mirror_h)
}

pub(super) fn place_component(
    state: &mut CanvasParts<'_>,
    component_type: ComponentType,
    grid_pos: Point,
) {
    let grid_pos = held_place(&state.model.schematic, component_type, grid_pos);
    match component_type {
        ComponentType::Port => place_pending_port(state, grid_pos),
        ComponentType::CellInstance => {
            let Some(pending) = state
                .model
                .schematic
                .session
                .editor
                .pending_library_cell
                .as_ref()
            else {
                state.prompt("Choose a library cell to place.");
                state.model.schematic.cancel_tool();
                return;
            };
            let current = super::requests::editor_request_source(state);
            if state.schematic_edit_read_only()
                || state.model.schematic.session.editor.tool
                    != Tool::Place(ComponentType::CellInstance)
                || !pending.authority.matches(&current)
            {
                let armed = pending.authority.source();
                let notice = LIBRARY_CELL.stopped_elsewhere(Some(armed), &current, state.model);
                state
                    .model
                    .report_warning("Library cell not placed", notice);
                state.model.schematic.cancel_tool();
                return;
            }
            let library_cell = pending.binding.clone();
            let symbols = state.model.schematic_symbol_context();
            let workspace = &state.model.workspace;
            let step = format!("place {}", library_cell.master_name());
            let changed = state.model.schematic.with_undo(step, |schematic| {
                let id = schematic.add_library_cell_component(grid_pos, library_cell);
                connect_pins_inside_wires(workspace, schematic, id, &symbols);
            });
            if changed {
                state.model.schematic.session.editor.selection.clear();
                log::info!("Placed library cell instance at {:?}", grid_pos);
            }
        }
        // An armed stimulus is placed as a follower in this undo group, while
        // the project still holds it.
        _ => {
            if let Some(refusal) =
                crate::workbench::app::actions::stimulus_placement::armed_stimulus_refusal(
                    state.model,
                    component_type,
                )
            {
                state.model.report_warning("Source not placed", refusal);
                state.model.schematic.cancel_tool();
                return;
            }
            let symbols = state.model.schematic_symbol_context();
            let workspace = &state.model.workspace;
            let changed = state.model.schematic.with_undo(
                format!(
                    "place {}",
                    rspice_schematic_editor::primitive_name(component_type)
                ),
                |schematic| {
                    let id = schematic.add_armed_component(component_type, grid_pos);
                    connect_pins_inside_wires(workspace, schematic, id, &symbols);
                },
            );
            if changed {
                state.model.schematic.session.editor.selection.clear();
                log::info!("Placed {:?} at {:?}", component_type, grid_pos);
            }
        }
    }
}

fn place_pending_design_note(state: &mut CanvasParts<'_>, grid_pos: Point) {
    let Some(mut pending) = state
        .model
        .schematic
        .session
        .editor
        .pending_design_note
        .clone()
    else {
        state.prompt_warning("No note is armed. Reopen Place text or note.");
        state.model.schematic.cancel_tool();
        return;
    };
    if state.schematic_edit_read_only() {
        state.prompt_warning("Note not placed: the active schematic is read-only.");
        state.model.schematic.cancel_tool();
        return;
    }
    // A note holds nothing of the drawing it was started on, so an edit
    // made there since does not stop it; another drawing or sheet does.
    let current = super::requests::editor_request_source(state);
    let authority_matches = pending
        .source
        .as_ref()
        .is_some_and(|source| source.same_place(&current));
    if !authority_matches {
        let notice = NOTE.stopped_elsewhere(pending.source.as_ref(), &current, state.model);
        state.model.report_warning("Note not placed", notice);
        state.model.schematic.cancel_tool();
        return;
    }
    pending.topology_version = state.model.schematic.topology_version();
    pending.expected_design_notes = state.model.schematic.document().design_notes.clone();
    let kind = pending.kind.label();
    match state
        .model
        .schematic
        .place_pending_design_note(grid_pos, pending)
    {
        Ok(_) => {
            state.model.schematic.cancel_tool();
            state.sync_active_schematic_to_workspace();
            state.prompt(format!("{kind} placed."));
        }
        Err(error) => {
            state.prompt_warning(format!("Note not placed: {error}"));
            state.model.schematic.cancel_tool();
        }
    }
}

fn handle_documentation_shape_click(
    state: &mut CanvasParts<'_>,
    grid_pos: Point,
    finish_polygon: bool,
) {
    state
        .model
        .schematic
        .session
        .editor
        .documentation_shape_drawing
        .keyboard_cursor = Some(grid_pos);
    state
        .model
        .schematic
        .session
        .editor
        .documentation_shape_drawing
        .keyboard_active = false;
    let Some(pending) = state
        .model
        .schematic
        .session
        .editor
        .pending_documentation_shape
        .as_ref()
    else {
        state.prompt_warning("No shape is armed. Choose one from Place, Shape.");
        state.model.schematic.cancel_tool();
        return;
    };
    if let Some(refusal) = shape_authority_refusal(state, pending) {
        stop_shape(state, refusal);
        return;
    }
    let kind = pending.kind;
    match state
        .model
        .schematic
        .session
        .editor
        .documentation_shape_drawing
        .add_point(kind, grid_pos)
    {
        Ok(auto_commit) if auto_commit || finish_polygon => {
            finish_documentation_shape(state, kind);
        }
        Ok(_) => {}
        Err(error) => report_documentation_shape_error(state, error),
    }
}

fn shape_input_view<'a>(state: &'a CanvasParts<'_>) -> ShapeInputView<'a> {
    ShapeInputView {
        drawing: &state
            .model
            .schematic
            .session
            .editor
            .documentation_shape_drawing,
        kind: state
            .model
            .schematic
            .session
            .editor
            .pending_documentation_shape
            .as_ref()
            .map(|pending| pending.kind),
        snap_engine: &state.model.schematic.session.editor.snap_engine,
        grid_size: state.model.schematic.document().grid_size,
    }
}

fn handle_documentation_shape_keyboard(
    ui: &Ui,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    grid_size: i32,
) {
    if let Some(transition) = documentation_shape_input::keyboard(
        ui,
        response,
        viewport,
        shape_input_view(state),
        grid_size,
    ) {
        let request = capture_shape_input(state, transition);
        apply_shape_input(state, request);
    }
}

pub fn capture_shape_input(
    state: &CanvasParts<'_>,
    transition: ShapeInputTransition,
) -> ShapeInputRequest {
    ShapeInputRequest {
        source: super::requests::editor_request_source(state),
        kind: state
            .model
            .schematic
            .session
            .editor
            .pending_documentation_shape
            .as_ref()
            .map(|pending| pending.kind),
        transition,
    }
}

pub fn apply_shape_input(state: &mut CanvasParts<'_>, request: ShapeInputRequest) {
    if request.source != super::requests::editor_request_source(state)
        || request.kind
            != state
                .model
                .schematic
                .session
                .editor
                .pending_documentation_shape
                .as_ref()
                .map(|pending| pending.kind)
        || request.transition.expected
            != state
                .model
                .schematic
                .session
                .editor
                .documentation_shape_drawing
        || state.model.schematic.session.editor.tool != Tool::DocumentationShape
        || state.application_modal_open()
    {
        return;
    }
    state
        .model
        .schematic
        .session
        .editor
        .documentation_shape_drawing = request.transition.next;
    match request.transition.action {
        Some(ShapeInputAction::PlacePoint(cursor)) => {
            handle_documentation_shape_click(state, cursor, false);
            if state.model.schematic.session.editor.tool == Tool::DocumentationShape {
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .documentation_shape_drawing
                    .keyboard_active = true;
            }
        }
        Some(ShapeInputAction::PointerPoint(point)) => {
            handle_documentation_shape_click(state, point, false);
        }
        Some(ShapeInputAction::FinishPolygon) => finish_documentation_polygon(state),
        None => {}
    }
}

fn finish_documentation_polygon(state: &mut CanvasParts<'_>) {
    let Some(kind) = state
        .model
        .schematic
        .session
        .editor
        .pending_documentation_shape
        .as_ref()
        .map(|pending| pending.kind)
    else {
        return;
    };
    if kind == crate::state::DocumentationShapeKind::Polygon {
        finish_documentation_shape(state, kind);
    }
}

fn finish_documentation_shape(
    state: &mut CanvasParts<'_>,
    kind: crate::state::DocumentationShapeKind,
) {
    let geometry = match state
        .model
        .schematic
        .session
        .editor
        .documentation_shape_drawing
        .geometry(kind)
    {
        Ok(geometry) => geometry,
        Err(error) => {
            report_documentation_shape_error(state, error);
            return;
        }
    };
    let Some(mut pending) = state
        .model
        .schematic
        .session
        .editor
        .pending_documentation_shape
        .clone()
    else {
        return;
    };
    if let Some(refusal) = shape_authority_refusal(state, &pending) {
        stop_shape(state, refusal);
        return;
    }
    // A shape's points are drawn where it lands, so an edit made to the
    // drawing while it was drawn does not stop it.
    pending.topology_version = state.model.schematic.topology_version();
    pending.expected_shapes = state
        .model
        .schematic
        .document()
        .documentation_shapes
        .clone();
    match state
        .model
        .schematic
        .commit_documentation_shape(pending, geometry)
    {
        Ok(_) => {
            state.model.schematic.cancel_tool();
            state.sync_active_schematic_to_workspace();
            state.prompt(format!("{} placed.", kind.label()));
        }
        Err(error) => {
            report_documentation_shape_error(state, error);
            if matches!(
                error,
                crate::state::DocumentationShapeError::ReadOnly
                    | crate::state::DocumentationShapeError::StaleDocument
            ) {
                state.model.schematic.cancel_tool();
            }
        }
    }
}

/// Why an armed shape may not go into the drawing in front.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ShapeRefusal {
    /// The view is read-only, which its banner says.
    ReadOnly,
    /// The shape was chosen on another drawing or sheet, with the notice
    /// that says which.
    ArmedElsewhere(String),
}

/// Why an armed shape may not go into the drawing in front: a read-only
/// view, or a shape armed on another drawing or sheet. An edit to this
/// drawing since is no reason.
fn shape_authority_refusal(
    state: &CanvasParts<'_>,
    pending: &crate::state::PendingDocumentationShapePlacement,
) -> Option<ShapeRefusal> {
    if state.schematic_edit_read_only() {
        return Some(ShapeRefusal::ReadOnly);
    }
    let current = super::requests::editor_request_source(state);
    let same_place = pending
        .source
        .as_ref()
        .is_some_and(|source| source.same_place(&current));
    (!same_place).then(|| {
        let notice = SHAPE.stopped_elsewhere(pending.source.as_ref(), &current, state.model);
        ShapeRefusal::ArmedElsewhere(notice)
    })
}

/// Let the armed shape go for `refusal`, saying why: a read-only view on
/// the status line, as its banner does; a shape armed elsewhere, which
/// stops, in a notice.
fn stop_shape(state: &mut CanvasParts<'_>, refusal: ShapeRefusal) {
    match refusal {
        ShapeRefusal::ReadOnly => {
            state.prompt_warning("Shape not placed: the active schematic is read-only.");
        }
        ShapeRefusal::ArmedElsewhere(notice) => {
            state.model.report_warning("Shape not placed", notice);
        }
    }
    state.model.schematic.cancel_tool();
}

/// `reason`, a clause that follows a colon, as a notice's own sentence:
/// its first letter capital and a full stop at its end.
pub(crate) fn notice_sentence(reason: &str) -> String {
    let reason = reason.trim();
    let mut characters = reason.chars();
    let mut sentence: String = characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default();
    if !sentence.ends_with(['.', '!', '?']) {
        sentence.push('.');
    }
    sentence
}

fn report_documentation_shape_error(
    state: &mut CanvasParts<'_>,
    error: crate::state::DocumentationShapeError,
) {
    state.prompt_warning(format!("Shape not placed: {error}"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JunctionPlacementOutcome {
    Placed(Point),
    Removed(Point),
    /// The dot marks a point where three or more conductor ends meet, and
    /// automatic junctions keep it while they do.
    Required(Point),
    NoIntersection,
    MixedBus,
}

/// Whether the active sheet's wires and pins make a dot due at `point`
/// whether or not one is placed there: a T, three wire ends or wires on a
/// pin, as opposed to a crossing that only a placed dot joins.
fn dot_required_on_active_sheet(state: &CanvasParts<'_>, point: Point) -> bool {
    let document = state.model.schematic.document();
    let sheet = rspice_design::schematic::document::SchematicDocument {
        wires: state
            .design_view()
            .objects_on_active_sheet(&document.wires, |wire| wire.id)
            .into_owned(),
        components: state
            .design_view()
            .objects_on_active_sheet(&document.components, |part| part.id)
            .into_owned(),
        ..Default::default()
    };
    rspice_design::schematic::junction_edit::JunctionRule::for_document(&sheet)
        .dot_belongs(point, false)
}

fn commit_explicit_junction(
    state: &mut CanvasParts<'_>,
    requested: Point,
) -> JunctionPlacementOutcome {
    let grid_size = state.model.schematic.document().grid_size;
    let Some(target) = state
        .design_view()
        .nearest_junction_candidate(requested, grid_size)
    else {
        return JunctionPlacementOutcome::NoIntersection;
    };

    let buses = state
        .design_view()
        .objects_on_active_sheet(&state.model.schematic.document().buses, |item| item.id);
    if buses.iter().any(|bus| bus.contains_point(target)) {
        return JunctionPlacementOutcome::MixedBus;
    }

    if let Some(junction_id) = state.design_view().active_junction_at(target) {
        let automatic = state.model.schematic.session.editor.automatic_junctions;
        if automatic && dot_required_on_active_sheet(state, target) {
            return JunctionPlacementOutcome::Required(target);
        }
        state
            .model
            .schematic
            .with_undo("remove junction", |schematic| {
                schematic.remove_junction(junction_id);
            });
        return JunctionPlacementOutcome::Removed(target);
    }

    if state
        .model
        .schematic
        .with_undo("place junction", |schematic| {
            schematic.add_junction(target);
        })
    {
        state.model.schematic.session.editor.selection.clear();
    }
    JunctionPlacementOutcome::Placed(target)
}

/// The names the netlist gives the nets whose wires on the active sheet pass
/// through `point`, each once, in netlist order.
fn nets_through(state: &CanvasParts<'_>, point: Point) -> Vec<String> {
    let document = state.model.schematic.document();
    let wires = state
        .design_view()
        .objects_on_active_sheet(&document.wires, |wire| wire.id)
        .iter()
        .filter(|wire| wire.contains_point(point))
        .map(|wire| wire.id)
        .collect::<Vec<_>>();
    if wires.is_empty() {
        return Vec::new();
    }
    live_design_nets(state.model)
        .iter()
        .filter(|net| net.wire_ids.iter().any(|id| wires.contains(id)))
        .map(|net| net.name.clone())
        .collect()
}

/// " on VOUT" when the wires through `point` make one net, else nothing: a
/// crossing whose dot was removed is two nets, and names neither.
fn on_one_net(state: &CanvasParts<'_>, point: Point) -> String {
    match nets_through(state, point).as_slice() {
        [net] => format!(" on {net}"),
        _ => String::new(),
    }
}

pub(super) fn handle_junction_click(state: &mut CanvasParts<'_>, requested: Point) {
    // What a click did goes to the status line; why it did nothing is said
    // beside the pointer, where the red ring stands.
    let refusal = match commit_explicit_junction(state, requested) {
        JunctionPlacementOutcome::Placed(point) => {
            let done = format!("Added a junction{}.", on_one_net(state, point));
            state.prompt(done);
            return;
        }
        JunctionPlacementOutcome::Removed(point) => {
            let done = format!("Removed the junction{}.", on_one_net(state, point));
            state.prompt(done);
            return;
        }
        JunctionPlacementOutcome::Required(point) => format!(
            "The junction{} stays: three or more conductors meet there.",
            on_one_net(state, point)
        ),
        JunctionPlacementOutcome::NoIntersection => {
            "No junction: two conductors do not meet there.".to_owned()
        }
        JunctionPlacementOutcome::MixedBus => {
            "No junction: a wire joins a bus through a bus tap.".to_owned()
        }
    };
    state.refuse_at_pointer(refusal);
}

fn handle_select_click(
    ui: &Ui,
    state: &mut CanvasParts<'_>,
    hit: PointerHit,
    hit_radius: i32,
    symbol_context: &SchematicSymbolContext,
    viewport: &Viewport,
    pointer_pos: egui::Pos2,
) {
    // Ctrl, Shift, and the platform command modifier extend the selection;
    // a plain click replaces it. On touch the strip's add latch stands in
    // for the modifier.
    let additive = ui.input(|i| i.modifiers.ctrl || i.modifiers.shift || i.modifiers.command)
        || (rspice_schematic_editor::view::pointer_target::canvas_touch_mode(ui.ctx())
            && rspice_schematic_editor::view::mobile_controls::touch_latches(ui.ctx()).select_add);
    let alt_held = ui.input(|i| i.modifiers.alt);

    // The click that opens or closes the overlap chooser selects nothing; a
    // plain click again on the same spot takes the next object under it.
    if super::pick_chooser::chooser_takes_click(ui.ctx()) {
        return;
    }
    // A plain click on the reference lettered by an off-sheet connector's
    // flag goes to the partner it names.
    if !additive
        && super::off_sheet_follow::follow_partner_reference(
            ui.ctx(),
            state,
            symbol_context,
            viewport,
            pointer_pos,
        )
    {
        return;
    }
    let target = super::pick_chooser::click_target(
        ui.ctx(),
        state.model,
        state.design,
        rspice_schematic_editor::view::pointer_target::PointerQuery {
            hit,
            radius: hit_radius,
            position: pointer_pos,
        },
        symbol_context,
        viewport,
        additive,
    );
    let request = rspice_schematic_editor::requests::EditorRequest {
        source: super::requests::editor_request_source(state),
        selection: state.model.schematic.session.editor.selection.clone(),
        action: rspice_schematic_editor::requests::EditorAction::SelectPointer {
            target,
            additive,
            alt_held,
        },
    };
    super::requests::apply_editor_request(state, request);
    // A click on a swept part's values opens its sweep again.
    if !additive
        && let Some(PointerTarget::Component(id)) = target
        && super::part_sweep::swept_value_at(
            &state.facts(),
            symbol_context,
            viewport,
            ui.ctx(),
            pointer_pos,
            id,
        )
        .is_some()
    {
        super::part_sweep::open(state, id, None);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProbeSignalOutcome {
    /// The last run holds the signal, and the results workspace was asked to
    /// plot it; it says what it did.
    PlotRequested,
    GroundReference,
    SavedOutputCreated {
        plan_name: String,
    },
    SavedOutputAlreadyPresent {
        plan_name: String,
    },
    /// No run is shown, and the save choice keeps the signal on every run
    /// anyway: the probe's flag alone has the next run plot it, with no
    /// output of the plan's.
    PlottedAfterNextRun,
    NotInLastRun,
    Rejected {
        reason: String,
    },
}

fn is_ground_voltage_expression(expression: &str) -> bool {
    normalized_probe_expression(expression) == "v(0)"
}

fn unique_probe_output_name(outputs: &[SavedOutput], preferred: &str) -> String {
    if preferred.len() <= 256
        && !outputs
            .iter()
            .any(|output| output.name.eq_ignore_ascii_case(preferred))
    {
        return preferred.to_owned();
    }

    for ordinal in 1..=outputs.len().saturating_add(1) {
        let candidate = format!("Schematic probe {ordinal}");
        if !outputs
            .iter()
            .any(|output| output.name.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
    }
    unreachable!("one more generated name than existing outputs must be available")
}

/// The last run's trace of `probe_name`: the active analysis's when it holds
/// the signal, else that of the first other analysis of the run that does,
/// so a net only another analysis kept is still shown (the dock's Plot page
/// follows the trace to its analysis). `None` while the run is not of the
/// drawing as it stands ([`shown_run_is_stale`]).
fn materialized_probe_trace(
    model: &Model,
    probe_name: &str,
) -> Option<rspice_results_ui::selection::SelectedResultTrace> {
    if !model.result_mapping_is_current() {
        return None;
    }
    let run = model.simulation.active_run()?;
    let active = model.simulation.active_analysis().and_then(|analysis| {
        run.analyses
            .iter()
            .position(|candidate| std::ptr::eq(candidate, analysis))
    });
    let wanted = normalized_probe_expression(probe_name);
    active
        .into_iter()
        .chain((0..run.analyses.len()).filter(|index| Some(*index) != active))
        .find_map(|analysis_index| {
            let waveform_index =
                run.analyses[analysis_index]
                    .waveforms
                    .iter()
                    .position(|waveform| {
                        normalized_probe_expression(&waveform.name) == wanted
                            || waveform.name.eq_ignore_ascii_case(probe_name)
                    })?;
            rspice_results_ui::selection::SelectedResultTrace::from_run_indices(
                run,
                analysis_index,
                waveform_index,
            )
        })
}

/// Whether the shown run is of another drawing than the one in front as it
/// stands, most often the same one before its last edit: an edit may give a
/// generated net name to another conductor, so a probe plots nothing from
/// such a run, as the canvas lends its trace colours to no wire.
fn shown_run_is_stale(model: &Model) -> bool {
    model.simulation.active_run().is_some() && !model.result_mapping_is_current()
}

/// Why a probe plots nothing from the shown run, in [`shown_run_is_stale`]'s case.
const STALE_RUN: &str = "the drawing has changed since the last run";

/// Ask the results workspace to plot the last run's trace of `spelling`, as
/// a tick in its Data Browser does, and to select it. `None` when the last
/// run does not hold the signal.
fn plot_materialized_trace(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    plot: ProbePlot,
) -> Option<ProbeSignalOutcome> {
    let trace = materialized_probe_trace(state.model, spelling.engine())?;
    state.workbench.outbox.push(PlotProbedTrace {
        trace,
        plot,
        display: spelling.display().to_owned(),
    });
    Some(ProbeSignalOutcome::PlotRequested)
}

#[derive(Debug, Clone)]
struct ProbeOutputBinding {
    plan_name: String,
    created: bool,
}

/// Make sure the active plan saves `spelling`'s signal for the next run.
///
/// `origin` says who owns a new output. A probe marker owns its own, which
/// lives as long as the marker does. An action that keeps no marker, the net
/// inspector's Plot, gives it to the plan, since a probe-owned output with
/// no marker behind it is dropped when the run is prepared; for the same
/// reason it takes over a probe-owned output of the signal it finds.
fn ensure_plan_probe_output(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    origin: SavedOutputOrigin,
) -> Result<ProbeOutputBinding, String> {
    let setup = state.model.sim_setup.clone();
    let plan_id = setup.stable_analysis_plan()?.id();
    let plan_name = setup.active_plan_name().to_string();
    let expression = spelling.engine().trim();
    let expression_key = normalized_probe_expression(expression);
    let existing = state
        .model
        .workspace
        .content
        .plan_data(plan_id)
        .and_then(|payload| {
            payload
                .saved_outputs
                .iter()
                .find(|output| {
                    output.kind() == SavedOutputKind::RawVoltageOrCurrent
                        && normalized_probe_expression(&output.source_expression) == expression_key
                })
                .cloned()
        });
    if let Some(existing) = existing {
        if origin != SavedOutputOrigin::Plan || existing.origin != SavedOutputOrigin::SchematicProbe
        {
            return Ok(ProbeOutputBinding {
                plan_name,
                created: false,
            });
        }
        let mut workspace = state.model.workspace.clone();
        let id = existing.id;
        workspace
            .content
            .replace_saved_output(plan_id, id, existing.with_origin(SavedOutputOrigin::Plan))
            .map_err(|error| error.to_string())?;
        publish_plan_outputs(
            state,
            setup,
            workspace,
            format!("Kept {expression} as a test output."),
        )?;
        return Ok(ProbeOutputBinding {
            plan_name,
            created: true,
        });
    }

    let output_name = unique_probe_output_name(
        state
            .model
            .workspace
            .content
            .plan_data(plan_id)
            .map_or(&[], |payload| payload.saved_outputs.as_slice()),
        spelling.display().trim(),
    );
    let output = SavedOutput::new(
        output_name,
        expression,
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )?
    .with_origin(origin);
    let preflight =
        crate::simulation::SimulationController::new().saved_output_preflight(state.model, &output);
    if let rspice_simulation::output_contract::SavedOutputSemanticStatus::Invalid { reason } =
        preflight.semantic_status()
    {
        return Err(format!(
            "the active test cannot materialize this probe: {reason}"
        ));
    }

    let mut workspace = state.model.workspace.clone();
    workspace
        .content
        .add_saved_output(plan_id, output)
        .map_err(|error| error.to_string())?;
    publish_plan_outputs(
        state,
        setup,
        workspace,
        format!("Added schematic probe output {expression}."),
    )?;
    Ok(ProbeOutputBinding {
        plan_name,
        created: true,
    })
}

/// Validate a changed output list and commit it with the plan setup in one
/// step, so a failure leaves the live configuration as it was. The step is
/// one of the setup's own, which Undo on a Simulate page takes back.
fn publish_plan_outputs(
    state: &mut CanvasParts<'_>,
    mut setup: rspice_app_state::workbench::app_state::sim_setup::SimSetupState,
    workspace: rspice_app_state::state::ProjectWorkspace,
    description: String,
) -> Result<(), String> {
    workspace
        .content
        .validate_simulation_configuration()
        .map_err(|error| error.to_string())?;
    // An output added leaves the runs current: the plan's model says which
    // changes to its payload do.
    let plan_id = setup.stable_analysis_plan()?.id();
    let receipt = setup
        .commit_active_plan_payload_change(
            description,
            state.model.workspace.content.plan_data(plan_id),
            workspace.content.plan_data(plan_id),
        )
        .map_err(|error| error.to_string())?;
    let step = state
        .model
        .setup_snapshot(crate::workbench::app_state::design_history::SetupParts::PLAN_DATA);
    state.model.sim_setup = setup;
    state.model.workspace = workspace;
    state.model.record_setup_change("probe", step);
    state.runs.preflight.invalidate();
    state.model.record_plan_receipt(receipt.status_line());
    Ok(())
}

/// Look at a signal: plot what the last run holds of it, and write nothing.
/// Looking edits neither the drawing nor the plan, so the run looked at stays
/// current. Only a signal the run does not hold is saved, for the next run
/// to plot, and its probe keeps a flag that says the design saves it.
/// Before any run, a net the save choice keeps anyway keeps the flag alone:
/// it has the next run plot the net, and the plan gains no output.
///
/// The saved-output fallback publishes a cloned, fully validated workspace
/// and plan setup together. Failures therefore leave the live configuration
/// unchanged. Existing raw outputs are identified by their source expression,
/// making repeated probes idempotent even if an output was named elsewhere.
/// That expression is the engine's, never the reader's: two instances of one
/// master show the same `V(n1)` and request two different nodes.
fn request_probe_signal(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    plot: ProbePlot,
) -> ProbeSignalOutcome {
    request_probe_plot(state, spelling, plot, None)
}

/// Keep a signal: the active plan saves it on every run, as well as the plot
/// showing it now. A kept probe owns its output, which lives as long as its
/// flag does.
fn keep_probe_signal(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    plot: ProbePlot,
) -> ProbeSignalOutcome {
    request_probe_plot(
        state,
        spelling,
        plot,
        Some(SavedOutputOrigin::SchematicProbe),
    )
}

/// The net inspector's Plot button: on the plot, or off it when it is
/// there. Before any run, a net the save choice keeps anyway is flagged as
/// a probe click flags it; otherwise it keeps no marker, so what it saves
/// for a next run that is to hold the signal is the plan's.
fn request_net_plot(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    _plot: ProbePlot,
) -> ProbeSignalOutcome {
    if is_ground_voltage_expression(spelling.engine()) {
        return ProbeSignalOutcome::GroundReference;
    }
    if let Some(outcome) = plot_materialized_trace(state, spelling, ProbePlot::Toggle) {
        return outcome;
    }
    kept_by_save_choice(state, spelling)
        .unwrap_or_else(|| save_for_next_run(state, spelling, SavedOutputOrigin::Plan))
}

/// Plot `spelling`'s signal as `plot` asks. `keep` saves it for every run
/// first, owned by `keep`; without it the plan is written only when the
/// last run does not hold the signal, and then the probe owns the output.
fn request_probe_plot(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    plot: ProbePlot,
    keep: Option<SavedOutputOrigin>,
) -> ProbeSignalOutcome {
    if is_ground_voltage_expression(spelling.engine()) {
        return ProbeSignalOutcome::GroundReference;
    }
    let Some(origin) = keep else {
        return plot_materialized_trace(state, spelling, plot)
            .or_else(|| kept_by_save_choice(state, spelling))
            .unwrap_or_else(|| {
                save_for_next_run(state, spelling, SavedOutputOrigin::SchematicProbe)
            });
    };
    let binding = match ensure_plan_probe_output(state, spelling, origin) {
        Ok(binding) => binding,
        Err(reason) => return ProbeSignalOutcome::Rejected { reason },
    };
    if let Some(outcome) = plot_materialized_trace(state, spelling, plot) {
        return outcome;
    }
    saved_outcome(binding)
}

/// Before any run is shown, a net's voltage the plan's save choice keeps on
/// every run anyway needs no output of the plan's: the probe's flag has the
/// next run plot it, as a PSpice marker placed before a run does, and
/// taking the flag off drops it. An output row would only repeat what the
/// choice saves. `None` when the choice would not keep it, and the plan
/// must save it, while a run is shown, or with no plan to run.
fn kept_by_save_choice(
    state: &CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
) -> Option<ProbeSignalOutcome> {
    (state.model.simulation.active_run().is_none()
        && state.model.sim_setup.stable_analysis_plan().is_ok()
        && save_choice_keeps_voltage(state.model, spelling.engine()))
    .then_some(ProbeSignalOutcome::PlottedAfterNextRun)
}

/// Whether the plan's save choice keeps `expression`, one net's voltage at
/// the occurrence in front, on every run: Save all, at a depth and in a
/// block its depth and block rules keep.
fn save_choice_keeps_voltage(model: &Model, expression: &str) -> bool {
    let expression = expression.trim();
    let single_node = expression
        .get(..2)
        .is_some_and(|head| head.eq_ignore_ascii_case("v("))
        && !expression.contains(',');
    let policy = &model.sim_setup.save_policy;
    if !single_node || policy.output_selection_mode != OutputSelectionMode::SaveAll {
        return false;
    }
    let content = &model.workspace.content;
    let occurrence = content.occurrence_path();
    let rules = model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .and_then(|plan| content.plan_data(plan.id()))
        .map(|payload| payload.save_blocks.as_slice())
        .unwrap_or_default();
    // The cell of each level below the root, the masters descended through.
    let cells: Vec<&str> = content
        .hierarchy_stack
        .iter()
        .skip(1)
        .map(|master| master.cell.as_str())
        .collect();
    let rule = rule_in_force(
        rules,
        BlockAt {
            path: &occurrence,
            cells: &cells,
        },
    );
    keeps_block(policy, rule, occurrence.depth())
}

/// Save a signal the last run does not hold, for the next run to plot.
fn save_for_next_run(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    origin: SavedOutputOrigin,
) -> ProbeSignalOutcome {
    match ensure_plan_probe_output(state, spelling, origin) {
        Ok(binding) => saved_outcome(binding),
        Err(reason) => ProbeSignalOutcome::Rejected { reason },
    }
}

fn saved_outcome(binding: ProbeOutputBinding) -> ProbeSignalOutcome {
    if binding.created {
        ProbeSignalOutcome::SavedOutputCreated {
            plan_name: binding.plan_name,
        }
    } else {
        ProbeSignalOutcome::SavedOutputAlreadyPresent {
            plan_name: binding.plan_name,
        }
    }
}

/// A read-only view writes neither its drawing nor the plan, so a probe there
/// plots what the last run holds and asks the next run for nothing.
fn request_retained_probe_signal(
    state: &mut CanvasParts<'_>,
    spelling: &OccurrenceProbeSpelling,
    plot: ProbePlot,
) -> ProbeSignalOutcome {
    if is_ground_voltage_expression(spelling.engine()) {
        return ProbeSignalOutcome::GroundReference;
    }
    plot_materialized_trace(state, spelling, plot).unwrap_or(ProbeSignalOutcome::NotInLastRun)
}

/// Whether the last run's trace of `display`, the voltage or current of the
/// local `name`, is on the plot now, as the results workspace shows it.
pub(crate) fn probe_trace_plotted(
    model: &Model,
    results: &dyn crate::workbench::framework::ports::ResultsPort,
    name: &str,
    display: &str,
) -> bool {
    let Ok(spelling) = probe_spelling_for(model, name, display) else {
        return false;
    };
    let Some((trace, run)) =
        materialized_probe_trace(model, spelling.engine()).zip(model.simulation.active_run())
    else {
        return false;
    };
    let Some((.., waveform)) = trace.resolve(run) else {
        return false;
    };
    let key = rspice_results::result_presentation::SourceWaveformPresentationKey::new(
        trace.analysis_key(),
        trace.source_name(),
    );
    results.waveform_visibility(&key, waveform.visible)
}

/// Re-spell a probe request at the occurrence the active tab is editing.
///
/// `display` is the expression the caller means and `name` is the local leaf
/// inside it. The two only compose when `display` is exactly `V(name)` or
/// `I(name)`; anything else — a marker's stored expression, an authored
/// quantity — already names an exact node and is used as written.
fn probe_spelling_for(
    model: &Model,
    name: &str,
    display: &str,
) -> Result<OccurrenceProbeSpelling, String> {
    let Some(quantity) = ['V', 'I'].into_iter().find(|quantity| {
        rspice_schematic_editor::view::cross_probe::wrapped_signal_name(display, *quantity)
            .is_some_and(|leaf| leaf == name)
    }) else {
        return Ok(OccurrenceProbeSpelling::verbatim(display));
    };
    if let Some(reason) = outside_the_simulated_design(model) {
        return Err(reason);
    }
    let occurrence = model.workspace.content.occurrence_path();
    OccurrenceProbeSpelling::for_leaf(&occurrence, quantity, name)
        .ok_or_else(|| unspellable_occurrence(&occurrence))
}

fn unspellable_occurrence(occurrence: &crate::state::InstancePath) -> String {
    format!("instance path {occurrence} has no name the engine can be asked for")
}

/// Commit a current probe on one element at the active occurrence. The reader
/// is shown the element's drawn name; the engine is asked for the element by
/// its own name, which a prefix, a behavioural lowering or a keyword makes
/// differ from the drawn one.
fn commit_element_current(
    state: &mut CanvasParts<'_>,
    drawn: &str,
    engine: &str,
    request: ProbeRequest,
    plot: ProbePlot,
) -> (OccurrenceProbeSpelling, ProbeSignalOutcome) {
    if let Some(reason) = outside_the_simulated_design(state.model) {
        return (
            OccurrenceProbeSpelling::verbatim(format!("I({drawn})")),
            ProbeSignalOutcome::Rejected { reason },
        );
    }
    let occurrence = state.model.workspace.content.occurrence_path();
    match OccurrenceProbeSpelling::for_element(&occurrence, 'I', drawn, engine) {
        Some(spelling) => {
            let outcome = request(state, &spelling, plot);
            (spelling, outcome)
        }
        None => (
            OccurrenceProbeSpelling::verbatim(format!("I({drawn})")),
            ProbeSignalOutcome::Rejected {
                reason: unspellable_occurrence(&occurrence),
            },
        ),
    }
}

/// Commit the current into pin `pin` of the element drawn `drawn` through
/// `request`, at the active occurrence.
fn commit_pin_current(
    state: &mut CanvasParts<'_>,
    drawn: &str,
    engine: &str,
    pin: &str,
    quantity: &str,
    request: ProbeRequest,
    plot: ProbePlot,
) -> (OccurrenceProbeSpelling, ProbeSignalOutcome) {
    let shown =
        || OccurrenceProbeSpelling::verbatim(format!("I({drawn}:{})", pin.to_ascii_lowercase()));
    if let Some(reason) = outside_the_simulated_design(state.model) {
        return (shown(), ProbeSignalOutcome::Rejected { reason });
    }
    let occurrence = state.model.workspace.content.occurrence_path();
    match OccurrenceProbeSpelling::for_terminal(&occurrence, drawn, engine, pin, quantity) {
        Some(spelling) => {
            let outcome = request(state, &spelling, plot);
            (spelling, outcome)
        }
        None => (
            shown(),
            ProbeSignalOutcome::Rejected {
                reason: unspellable_occurrence(&occurrence),
            },
        ),
    }
}

/// Resolve a probe at the active occurrence and commit it through `request`.
///
/// The spelling comes back with the outcome because every caller reports the
/// result to the reader, and the reader is owed the design's address rather
/// than the flattened node the engine answered on.
fn commit_probe_request(
    state: &mut CanvasParts<'_>,
    name: &str,
    display: &str,
    request: ProbeRequest,
    plot: ProbePlot,
) -> (OccurrenceProbeSpelling, ProbeSignalOutcome) {
    match probe_spelling_for(state.model, name, display) {
        Ok(spelling) => {
            let outcome = request(state, &spelling, plot);
            (spelling, outcome)
        }
        Err(reason) => (
            OccurrenceProbeSpelling::verbatim(display),
            ProbeSignalOutcome::Rejected { reason },
        ),
    }
}

/// Resolve a probed signal and report the exact committed outcome.
///
/// The canvas probe tool and the inspector's plot action commit the same
/// transaction, so a net can never be "plotted" by one surface and absent
/// from the other. Materialized data plots immediately; otherwise the active
/// simulation plan receives an idempotent saved-output contract.
pub(crate) fn toggle_probe_with_feedback(
    state: &mut CanvasParts<'_>,
    name: &str,
    display: &str,
) -> bool {
    if let Some(refusal) = net_plot_refusal(state.model, name, display) {
        state.prompt_warning(refusal);
        return false;
    }
    crate::state::one_undo_step(|| {
        let (spelling, outcome) =
            commit_probe_request(state, name, display, request_net_plot, ProbePlot::Toggle);
        // Before any run, a net the save choice keeps is flagged as a probe
        // click flags it: the flag is what has the next run plot it. A net
        // with no wire on the sheet to carry a flag is saved by the plan.
        let outcome = match outcome {
            ProbeSignalOutcome::PlottedAfterNextRun => match net_flag_place(state, name) {
                Some(place) => {
                    let binding = current_probe_output_binding(state, spelling.engine());
                    match retain_probe_flag(state, place, Some(&spelling), binding) {
                        Ok(_) => ProbeSignalOutcome::PlottedAfterNextRun,
                        Err(reason) => ProbeSignalOutcome::Rejected { reason },
                    }
                }
                None => save_for_next_run(state, &spelling, SavedOutputOrigin::Plan),
            },
            outcome => outcome,
        };
        let configuration_changed = matches!(
            &outcome,
            ProbeSignalOutcome::SavedOutputCreated { .. } | ProbeSignalOutcome::PlottedAfterNextRun
        );
        report_probe_outcome(state, spelling.display(), outcome);
        configuration_changed
    })
}

/// Inspector/navigation action: reveal a probe without ever toggling a
/// currently visible trace off.
pub(crate) fn ensure_probe_visible_with_feedback(
    state: &mut CanvasParts<'_>,
    name: &str,
    display: &str,
) -> bool {
    let (spelling, outcome) =
        commit_probe_request(state, name, display, request_probe_signal, ProbePlot::Show);
    let configuration_changed = matches!(&outcome, ProbeSignalOutcome::SavedOutputCreated { .. });
    report_probe_outcome(state, spelling.display(), outcome);
    configuration_changed
}

/// Whether the net `name`'s voltage `display` is kept: a probe flag of the
/// drawing saves it on every run.
pub(crate) fn probe_is_kept(model: &Model, name: &str, display: &str) -> bool {
    let Ok(spelling) = probe_spelling_for(model, name, display) else {
        return false;
    };
    let key = normalized_probe_expression(spelling.engine());
    model.schematic.document().probes.iter().any(|probe| {
        probe.enabled
            && probe
                .source_expression
                .as_deref()
                .is_some_and(|expression| normalized_probe_expression(expression) == key)
    })
}

/// Keep the net `name`'s voltage `display`: the plan saves it on every run,
/// a flag on one of the net's wires says so, and the plot shows it. Pressed
/// again on a kept net, the flags come off and the plan stops saving it.
/// Whether the plan changed.
/// What it saves and the flag are one step, which one Undo takes back.
pub(crate) fn toggle_kept_net_with_feedback(
    state: &mut CanvasParts<'_>,
    name: &str,
    display: &str,
) -> bool {
    crate::state::one_undo_step(|| toggle_kept_net_steps(state, name, display))
}

fn toggle_kept_net_steps(state: &mut CanvasParts<'_>, name: &str, display: &str) -> bool {
    if let Err(reason) = probe_edit_identity_is_current(state) {
        state.prompt_warning(format!("{display} not kept: {reason}."));
        return false;
    }
    if probe_is_kept(state.model, name, display) {
        let Ok(spelling) = probe_spelling_for(state.model, name, display) else {
            return false;
        };
        let key = normalized_probe_expression(spelling.engine());
        let flags: Vec<u64> = state
            .model
            .schematic
            .document()
            .probes
            .iter()
            .filter(|probe| {
                probe
                    .source_expression
                    .as_deref()
                    .is_some_and(|expression| normalized_probe_expression(expression) == key)
            })
            .map(|probe| probe.id)
            .collect();
        state.model.schematic.remove_probes(&flags);
        state.sync_active_schematic_to_workspace();
        state.prompt(format!("{display} is no longer saved on every run."));
        return true;
    }
    let Some(place) = net_flag_place(state, name) else {
        state.prompt_warning(format!("{display} not kept: {NO_WIRE_FOR_FLAG}."));
        return false;
    };
    let (spelling, outcome) =
        commit_probe_request(state, name, display, keep_probe_signal, ProbePlot::Show);
    if let ProbeSignalOutcome::Rejected { reason } = outcome {
        state.prompt_warning(format!("{display} not kept: {reason}."));
        return false;
    }
    let binding = current_probe_output_binding(state, spelling.engine());
    if let Err(reason) = retain_probe_flag(state, place, Some(&spelling), binding) {
        state.prompt_warning(format!("{display} not kept: {reason}."));
        return false;
    }
    state.prompt(format!("{display} is saved on every run."));
    true
}

/// Why Keep keeps no net that has no wire on the open sheet.
const NO_WIRE_FOR_FLAG: &str = "the net has no wire on this sheet to carry its flag";

/// Where a flag for the net `name` goes when no click placed it: the start of
/// the net's first wire on the open sheet. `None` when it has none there.
fn net_flag_place(state: &CanvasParts<'_>, name: &str) -> Option<Point> {
    net_flag_place_in(state.model, &state.design_view(), name)
}

fn net_flag_place_in(model: &Model, view: &DesignView<'_>, name: &str) -> Option<Point> {
    let nets = live_design_nets(model);
    let net = nets
        .iter()
        .find(|net| net.name.eq_ignore_ascii_case(name))?;
    let document = model.schematic.document();
    net.wire_ids.iter().find_map(|id| {
        document
            .wires
            .iter()
            .find(|wire| wire.id == *id && view.object_is_visible(wire.id))
            .and_then(|wire| wire.points.first().copied())
    })
}

/// Why Keep V(net) on every run would keep nothing for the net `name`,
/// in the words its refusal says (`display` is the voltage, "V(out)"): the
/// net has no wire on the open sheet to carry the flag, the open drawing is
/// outside the design the test simulates, or there is no test to save it
/// in. Nothing changes here: the net inspector greys the row with it.
pub(crate) fn net_keep_refusal(
    model: &Model,
    design: &DesignState,
    name: &str,
    display: &str,
) -> Option<String> {
    let view = super::parts::canvas_design_view(model, design);
    let reason = if net_flag_place_in(model, &view, name).is_none() {
        NO_WIRE_FOR_FLAG.to_owned()
    } else if let Some(reason) = outside_the_simulated_design(model) {
        reason
    } else {
        model.sim_setup.stable_analysis_plan().err()?.to_string()
    };
    Some(format!("{display} not kept: {reason}."))
}

/// Why the probe tool probes nothing on the drawing in front: it is outside
/// the design the test simulates. Nothing changes here: the tool is greyed
/// with it.
pub(crate) fn probe_tool_refusal(model: &Model) -> Option<String> {
    outside_the_simulated_design(model)
}

/// Why the net inspector's Plot of the net `name`'s voltage `display` would
/// plot nothing: the open drawing is outside the design the test simulates,
/// the occurrence in front has no name the engine can be asked for, or no
/// run is shown and no test can save it for the next one. Nothing changes
/// here: the button is greyed with it.
pub(crate) fn net_plot_refusal(model: &Model, name: &str, display: &str) -> Option<String> {
    let reason = match probe_spelling_for(model, name, display) {
        Err(reason) => reason,
        Ok(spelling)
            if model.simulation.active_run().is_none()
                && !is_ground_voltage_expression(spelling.engine()) =>
        {
            model.sim_setup.stable_analysis_plan().err()?.to_string()
        }
        Ok(_) => return None,
    };
    Some(format!("{display} not plotted: {reason}."))
}

/// Reveal already-retained evidence without authoring a future output. This
/// path keeps cross-probing useful for read-only library/testbench views while
/// preserving their write boundary.
pub(crate) fn ensure_retained_probe_visible_with_feedback(
    state: &mut CanvasParts<'_>,
    name: &str,
    display: &str,
) -> bool {
    let spelling = match probe_spelling_for(state.model, name, display) {
        Ok(spelling) => spelling,
        Err(reason) => {
            report_probe_outcome(state, display, ProbeSignalOutcome::Rejected { reason });
            return false;
        }
    };
    let outcome = if is_ground_voltage_expression(spelling.engine()) {
        ProbeSignalOutcome::GroundReference
    } else {
        plot_materialized_trace(state, &spelling, ProbePlot::Show).unwrap_or_else(|| {
            ProbeSignalOutcome::Rejected {
                reason: "no retained compatible waveform is available in this read-only view"
                    .to_owned(),
            }
        })
    };
    let shown = matches!(&outcome, ProbeSignalOutcome::PlotRequested);
    report_probe_outcome(state, spelling.display(), outcome);
    shown
}

fn report_probe_outcome(state: &mut CanvasParts<'_>, display: &str, outcome: ProbeSignalOutcome) {
    let stale = shown_run_is_stale(state.model);
    // What plots nothing is said beside the pointer as well: a probe click
    // depends on where it lands, so no control greys for it.
    let refused = matches!(
        outcome,
        ProbeSignalOutcome::GroundReference
            | ProbeSignalOutcome::NotInLastRun
            | ProbeSignalOutcome::Rejected { .. }
    );
    let said = match outcome {
        // The results workspace says what it did when it plots.
        ProbeSignalOutcome::PlotRequested => return,
        ProbeSignalOutcome::GroundReference => "Node 0 is the 0 V reference.".to_owned(),
        ProbeSignalOutcome::SavedOutputCreated { .. }
        | ProbeSignalOutcome::SavedOutputAlreadyPresent { .. }
            if stale =>
        {
            format!("{display} is plotted after the next run: {STALE_RUN}.")
        }
        ProbeSignalOutcome::NotInLastRun if stale => {
            format!("{display} is not plotted: {STALE_RUN}.")
        }
        ProbeSignalOutcome::PlottedAfterNextRun => {
            format!("{display} is plotted after the next run.")
        }
        ProbeSignalOutcome::SavedOutputCreated { plan_name } => format!(
            "{display} added to the saved outputs of {plan_name}; it is plotted after the next run."
        ),
        ProbeSignalOutcome::SavedOutputAlreadyPresent { plan_name } => format!(
            "{display} is already a saved output of {plan_name}; it is plotted after the next run."
        ),
        ProbeSignalOutcome::NotInLastRun => format!(
            "{display} is not in the last run, and a read-only view cannot add it to the test."
        ),
        ProbeSignalOutcome::Rejected { reason } => format!("{display} not saved: {reason}."),
    };
    if refused {
        state.refuse_at_pointer(said);
    } else {
        state.prompt(said);
    }
}

fn probe_edit_identity_is_current(state: &CanvasParts<'_>) -> Result<(), String> {
    if !matches!(
        state.model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    ) {
        return Err("the active cell/view is not a schematic document".to_owned());
    }
    if state.model.workspace.content.active_schematic_reference()
        != state.model.workspace.content.active_view
    {
        return Err("the active schematic identity changed before the probe was placed".to_owned());
    }
    if state.model.workspace.active_schematic().is_none() {
        return Err("the active schematic has no project-owned document buffer".to_owned());
    }
    if state.schematic_edit_read_only() {
        return Err("the active schematic is read-only".to_owned());
    }
    Ok(())
}

/// Whether the drawing in front is the root the plan simulates or an
/// occurrence descended from it: whether a net of it is a net of the run.
fn in_the_simulated_design(model: &Model) -> bool {
    model
        .workspace
        .content
        .occurrence_root()
        .key()
        .eq_ignore_ascii_case(&model.plan_root_reference().key())
}

/// Why the drawing in front has no signal of the run: it is a cell open on
/// its own, outside the design the plan simulates, so its `out` is not the
/// run's `out`. Virtuoso's direct plot works only on the test's design and
/// the levels descended from it. `None` when its nets are the run's.
fn outside_the_simulated_design(model: &Model) -> Option<String> {
    if in_the_simulated_design(model) {
        return None;
    }
    let root = model.plan_root_reference().cell;
    let cell = &model.workspace.content.active_view;
    let used = model
        .plan_projection_through_gesture()
        .is_ok_and(|projection| !projection.occurrences_of(cell).is_empty());
    let cell = &cell.cell;
    Some(if used {
        format!(
            "the test simulates {root}, and {cell} is open on its own: open {root} and descend into {cell}"
        )
    } else {
        format!("the test simulates {root}, which does not use {cell}")
    })
}

fn current_probe_output_binding(
    state: &CanvasParts<'_>,
    expression: &str,
) -> Option<(
    crate::product::SimulationPlanId,
    crate::product::SavedOutputId,
)> {
    let plan_id = state.model.sim_setup.stable_analysis_plan().ok()?.id();
    let expression_key = normalized_probe_expression(expression);
    let output_id = state
        .model
        .workspace
        .content
        .plan_data(plan_id)?
        .saved_outputs
        .iter()
        .find_map(|output| {
            (output.kind() == SavedOutputKind::RawVoltageOrCurrent
                && normalized_probe_expression(&output.source_expression) == expression_key)
                .then_some(output.id)
        })?;
    Some((plan_id, output_id))
}

/// Retain the marker for a probe. The marker is not selected: a probe click
/// leaves the selection as it was.
///
/// The marker's reference is the reader's spelling and its source expression is
/// the engine's, because the label is read on the drawing while the expression
/// is matched against a plan's saved outputs.
fn retain_probe_flag(
    state: &mut CanvasParts<'_>,
    position: Point,
    spelling: Option<&OccurrenceProbeSpelling>,
    binding: Option<(
        crate::product::SimulationPlanId,
        crate::product::SavedOutputId,
    )>,
) -> Result<u64, String> {
    probe_edit_identity_is_current(state)?;
    let source_expression = spelling.map(|spelling| spelling.engine().trim().to_owned());
    let label = spelling.map(|spelling| spelling.display().trim().to_owned());
    let validation_reference = label.as_deref().unwrap_or("P1");
    let draft = SchematicProbe::new(1, position, validation_reference, source_expression.clone())?;
    let source_key = source_expression
        .as_deref()
        .map(normalized_probe_expression);
    if let Some(existing_id) = state
        .model
        .schematic
        .document()
        .probes
        .iter()
        .find_map(|probe| {
            (probe.position == position
                && probe
                    .source_expression
                    .as_deref()
                    .map(normalized_probe_expression)
                    == source_key)
                .then_some(probe.id)
        })
    {
        let needs_binding_refresh = state
            .model
            .schematic
            .document()
            .probes
            .iter()
            .find(|probe| probe.id == existing_id)
            .is_some_and(|probe| {
                binding.is_some_and(|(plan_id, output_id)| {
                    probe.plan_id != Some(plan_id) || probe.saved_output_id != Some(output_id)
                })
            });
        if needs_binding_refresh {
            state
                .model
                .schematic
                .bind_probe_saved_output(existing_id, binding);
            state.sync_active_schematic_to_workspace();
        }
        return Ok(existing_id);
    }
    // The flag stands in the free room nearest its dot, off every label,
    // name and value already on the sheet.
    let flag_stem = {
        let symbols = super::frame_symbol_context(state.model);
        let name = probe_flag_name(&draft).chars().count();
        place_probe_flag(&state.design_view(), &symbols, position, name)
    };
    let probe_id = state.model.schematic.place_schematic_probe(
        position,
        flag_stem,
        label,
        source_expression,
        binding,
    )?;
    state.sync_active_schematic_to_workspace();
    Ok(probe_id)
}

/// Nets of the open view as the configured design resolves it: the test's,
/// for a drawing of the design it simulates, else the project's.
///
/// A configuration that does not resolve yields no name at all rather than
/// the editor buffer's answer: a probe carries its net name into a run
/// receipt, and a name taken from a hierarchy the design does not have is
/// wrong rather than approximate. The reason is logged so the gesture that
/// found no name is explicable.
pub(crate) fn live_design_nets(model: &Model) -> std::sync::Arc<Vec<DesignNet>> {
    let projection = if in_the_simulated_design(model) {
        model.plan_execution_projection()
    } else {
        model.workspace.design_projection(
            &model.library_manager,
            &model.workspace.content.active_view,
            &model.schematic,
        )
    };
    match projection {
        Ok(projection) => projection_nets(
            model.library_manager.catalog(),
            &projection,
            &model.workspace.content.active_view.key(),
        ),
        Err(error) => {
            log::warn!("Probe naming has no design projection: {error}");
            std::sync::Arc::new(Vec::new())
        }
    }
}

/// Light the net a canvas gesture selects, under the name the deck gives it.
///
/// The canvas traces nothing of its own: two separated wire groups one label
/// or one interface port joins are one net to the netlister, so they light
/// together and carry the node name a probe would emit. A gesture the design
/// resolves no net for lights nothing rather than falling back to whichever
/// group the pointer happened to land on.
pub(super) fn highlight_canvas_net(model: &mut Model, select: impl Fn(&DesignNet) -> bool) {
    let lit = live_design_nets(model)
        .iter()
        .find(|net| select(net))
        .map(|net| {
            let wire_ids: std::collections::HashSet<u64> = net.wire_ids.iter().copied().collect();
            (net.name.clone(), wire_ids)
        });
    match lit {
        Some((name, wire_ids)) => {
            log::info!("Highlighted net '{name}' with {} wires", wire_ids.len());
            model
                .schematic
                .session
                .editor
                .net_highlight
                .highlight_named_wires(name, wire_ids);
        }
        None => model.schematic.session.editor.net_highlight.clear(),
    }
}

/// The one net the selection is on, as Design ▸ Highlight net lights it: a
/// selected wire's (whole, a segment or a corner), the net a selected label
/// names, or the net a selected part's terminals are on. `Err` says why
/// there is none to light.
pub fn selected_net(
    model: &Model,
    net_highlighting: SchematicNetHighlighting,
) -> Result<String, &'static str> {
    if !net_highlighting.lights_selected_net() {
        return Err("Display options light no selected net");
    }
    let selection = &model.schematic.session.editor.selection;
    let wires = selection
        .wires
        .iter()
        .copied()
        .chain(
            selection
                .wire_segments
                .iter()
                .map(|segment| segment.wire_id),
        )
        .chain(selection.wire_vertices.iter().map(|vertex| vertex.wire_id))
        .collect::<std::collections::HashSet<_>>();
    let labels = model
        .schematic
        .document()
        .net_labels
        .iter()
        .filter(|label| selection.net_labels.contains(&label.id))
        .map(|label| label.name.as_str())
        .collect::<Vec<_>>();
    if wires.is_empty() && labels.is_empty() && selection.components.is_empty() {
        return Err("select a wire, a net label or a pin");
    }
    let nets = live_design_nets(model);
    let mut on = nets.iter().filter(|net| {
        net.wire_ids.iter().any(|id| wires.contains(id))
            || labels
                .iter()
                .any(|label| label.eq_ignore_ascii_case(&net.name))
            || net
                .terminals
                .iter()
                .any(|terminal| selection.components.contains(&terminal.component_id))
    });
    let net = on.next().ok_or("the selection is on no net")?;
    if on.next().is_some() {
        return Err("the selection is on more than one net");
    }
    Ok(net.name.clone())
}

/// Light the net the selection is on, and say which, or why none was lit.
pub fn highlight_selected_net(
    model: &mut Model,
    net_highlighting: SchematicNetHighlighting,
) -> Result<String, String> {
    let name = selected_net(model, net_highlighting)
        .map_err(|reason| format!("No net highlighted: {reason}."))?;
    highlight_canvas_net(model, |net| net.name == name);
    Ok(format!("Highlighted net {name}."))
}

fn exactly_one_net_name<'a>(mut matches: impl Iterator<Item = &'a DesignNet>) -> Option<String> {
    let name = matches.next()?.name.clone();
    matches.next().is_none().then_some(name)
}

/// Resolve the electrical name from the current schematic rather than
/// requiring a retained simulation run. Retained cross-probe data is only a
/// compatibility fallback when the live netlist projection cannot resolve a
/// source identity.
fn live_wire_probe_net_name(state: &CanvasParts<'_>, wire_id: u64) -> Option<String> {
    let nets = live_design_nets(state.model);
    exactly_one_net_name(nets.iter().filter(|net| net.wire_ids.contains(&wire_id)))
}

fn live_terminal_probe_net_name(
    state: &CanvasParts<'_>,
    component_id: u64,
    pin: &str,
    position: Point,
) -> Option<String> {
    let nets = live_design_nets(state.model);
    exactly_one_net_name(nets.iter().filter(|net| {
        net.terminals
            .iter()
            .any(|terminal| terminal.component_id == component_id && terminal.pin == pin)
    }))
    .or_else(|| {
        let wire_id = state.design_view().active_wire_at(position)?;
        exactly_one_net_name(nets.iter().filter(|net| net.wire_ids.contains(&wire_id)))
    })
}

fn retained_probe_net_name(state: &CanvasParts<'_>, position: Point) -> Option<String> {
    state
        .model
        .simulation
        .source
        .cross_probe
        .net_at_in(
            &state.model.workspace.content.active_view,
            state.model.schematic.topology_version(),
            super::sheet_visibility::active_sheet_id(state.model),
            position,
        )
        .cloned()
}

/// What a probe measures, unscoped: a click on a wire asks for a net's
/// voltage, a click on a pin for the current into it, a click on a part's
/// body for its current.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ComponentProbe {
    /// The voltage of a net.
    Voltage(String),
    /// The current of the element itself, shown by the name the drawing
    /// gives it and asked for by the name the engine knows it by.
    Current { drawn: String, engine: String },
    /// The current into one pin of a part whose pins each carry their own:
    /// shown `I(M1:d)`, asked for as the engine's `@m1[id]`; a module's pin
    /// `I(X1:out)`, asked for as `@x1[iout]`.
    PinCurrent {
        drawn: String,
        engine: String,
        pin: String,
        quantity: String,
    },
}

/// The engine's name for the current into pin `pin` of a part of `kind`,
/// for the families whose every terminal current the engine reports: a MOS
/// transistor's `d g s b`, a JFET's or MESFET's `d g s`, a bipolar
/// transistor's `c b e s`. Each is the current flowing into its pin, so a
/// part's pin currents sum to zero.
fn pin_current_quantity(kind: ComponentType, pin: &str) -> Option<&'static str> {
    let pins: &[(&str, &'static str)] = match kind {
        ComponentType::Nmos | ComponentType::Pmos => {
            &[("D", "id"), ("G", "ig"), ("S", "is"), ("B", "ib")]
        }
        ComponentType::Njfet
        | ComponentType::Pjfet
        | ComponentType::Nmesfet
        | ComponentType::Pmesfet => &[("D", "id"), ("G", "ig"), ("S", "is")],
        ComponentType::NpnBjt
        | ComponentType::PnpBjt
        | ComponentType::NpnBjt4
        | ComponentType::PnpBjt4 => &[("C", "ic"), ("B", "ib"), ("E", "ie"), ("S", "is")],
        _ => return None,
    };
    pins.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(pin))
        .map(|(_, quantity)| *quantity)
}

/// The engine's name for the current into pin `pin` of a cell instance
/// whose engine device is a Verilog-A module, a project module's or a
/// compact model's from the shelf: `i` and the port, as `@x1[iout]` reads
/// the module's meter on that port. `None` for a block drawn as a
/// schematic, whose pins carry no meter of their own.
fn module_pin_current_quantity(
    model: &Model,
    component: &crate::state::Component,
    pin: &str,
) -> Option<String> {
    if component.kind != ComponentType::CellInstance {
        return None;
    }
    let generated = component
        .library_cell
        .as_ref()
        .is_some_and(|binding| binding.is_generated_veriloga());
    (generated || model.instantiates_veriloga_view(component))
        .then(|| format!("i{}", pin.to_ascii_lowercase()))
}

/// The pin of `component` that ends exactly at `grid_pos`, by the name and
/// position its resolved symbol gives it. A cell instance without a
/// resolved symbol has no authoritative pin identity, so none.
pub(super) fn exact_pin(
    component: &crate::state::Component,
    grid_pos: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<String> {
    let resolved_symbol = symbol_context.resolved_symbol(component);
    if component.kind == ComponentType::CellInstance && resolved_symbol.is_none() {
        return None;
    }
    component
        .terminal_positions_resolved(resolved_symbol)
        .into_iter()
        .find(|(_, terminal)| *terminal == grid_pos)
        .map(|(pin, _)| pin)
}

/// The voltage at the pin of `component_id` that ends exactly at `grid_pos`:
/// the net it is on, as the design names it.
fn pin_voltage(
    state: &CanvasParts<'_>,
    component_id: u64,
    grid_pos: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<String> {
    let component = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)?;
    let pin = exact_pin(component, grid_pos, symbol_context)?;
    live_terminal_probe_net_name(state, component.id, &pin, grid_pos)
        .or_else(|| retained_probe_net_name(state, grid_pos))
}

/// The quantity and the local leaf a click on a component probes, unscoped.
///
/// The occurrence is applied later, at the request boundary: what the drawing
/// knows is `n1` and `R2`, and what makes those addresses is the tab.
fn component_probe_expression(
    state: &CanvasParts<'_>,
    component_id: u64,
    grid_pos: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<ComponentProbe> {
    let component = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)?;
    // A cell instance without an authored/resolved symbol has no authoritative
    // pin identity. Its generic two-pin placeholder geometry must never be
    // treated as an electrical source contract for a retained probe.
    if component.kind == ComponentType::CellInstance
        && symbol_context.resolved_symbol(component).is_none()
    {
        return None;
    }

    // A snapped click on an exact pin asks for the current into that pin, as
    // KiCad's and Altium's probes do; the voltage there is the wire's, or the
    // pin menu's Probe voltage. A part whose pins each carry their own current
    // is asked for that pin's; a two-pin part carries one current, the one
    // into its first pin, which either pin shows, as KiCad shows it. A body
    // click must never silently turn into whichever pin is nearest.
    if let Some(pin) = exact_pin(component, grid_pos, symbol_context) {
        if let Some(quantity) = pin_current_quantity(component.kind, &pin)
            .map(str::to_owned)
            .or_else(|| module_pin_current_quantity(state.model, component, &pin))
        {
            return Some(ComponentProbe::PinCurrent {
                drawn: component.spice_instance_name(),
                engine: component.engine_element_name(),
                pin,
                quantity,
            });
        }
        let two_pins = component.terminal_positions_resolved(None).len() == 2;
        return (two_pins && component.carries_one_current()).then(|| ComponentProbe::Current {
            drawn: component.spice_instance_name(),
            engine: component.engine_element_name(),
        });
    }

    // Structural objects and synthesized/multi-port blocks do not own one
    // unambiguous device-current observable. Their users must choose a
    // conductor or author an exact winding/lead expression. Ordinary emitted
    // SPICE devices use the conventional positive-reference I(instance)
    // quantity, including multi-terminal devices whose dialect defines that
    // accessor (for example the drain/reference lead of a MOS device). The
    // engine knows the device by the element the deck writes: a resistor
    // drawn `C4` is `RC4`, a limited VCVS drawn `E1` is the `B1` card, and a
    // memristor `MR1` is `YMEMRISTOR!MR1`.
    if !component.carries_one_current() {
        return None;
    }

    Some(ComponentProbe::Current {
        drawn: component.spice_instance_name(),
        engine: component.engine_element_name(),
    })
}

/// What a probe measures: the wire or the part a click or a menu named, or
/// the voltage at a part's pin, which the pin menu names.
#[derive(Debug, Clone, Copy)]
enum ProbeSubject {
    Wire(u64),
    Part(u64),
    PinVoltage(u64),
}

pub(super) fn handle_probe_click(
    state: &mut CanvasParts<'_>,
    grid_pos: Point,
    symbol_context: &SchematicSymbolContext,
    plot: ProbePlot,
) {
    let subject = probe_subject_at(state, grid_pos, symbol_context);
    probe_subject(state, grid_pos, subject, symbol_context, plot);
}

/// A Probe-tool click at `at` with `modifiers` held: Alt plots the power a
/// part absorbs; the second click of a double-click (`double`) shows the
/// signal its first click added alone; any other click adds the signal,
/// on a strip of its own with Command.
pub(super) fn probe_click(
    state: &mut CanvasParts<'_>,
    at: Point,
    symbol_context: &SchematicSymbolContext,
    modifiers: egui::Modifiers,
    double: bool,
) {
    if modifiers.alt {
        probe_power(state, at, symbol_context);
        return;
    }
    let plot = if double {
        ProbePlot::Replace
    } else {
        ProbePlot::for_click(modifiers)
    };
    handle_probe_click(state, at, symbol_context, plot);
}

/// Where a Probe-tool press or release at `screen` lands, as a click there
/// resolves it.
pub(super) fn probe_point(
    state: &CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
    screen: egui::Pos2,
) -> Option<Point> {
    match tool_pointer_view(state).action(Tool::Probe, viewport, symbol_context, screen)? {
        ToolPointerAction::Probe(at) => Some(at),
        _ => None,
    }
}

/// The modifiers held as the pointer clicked: those held now and those the
/// frame's button events carry, so a key let go in the frame of the click
/// still counts.
fn click_modifiers(ui: &egui::Ui) -> egui::Modifiers {
    ui.input(|input| {
        input
            .raw
            .events
            .iter()
            .fold(input.modifiers, |held, event| match event {
                egui::Event::PointerButton { modifiers, .. } => held | *modifiers,
                _ => held,
            })
    })
}

/// What a Probe-tool click at a grid point would plot, as the tag beside the
/// pointer names it, held while the pointer rests on that point and the
/// drawing stands still.
#[derive(Clone)]
struct ProbeTag {
    at: Point,
    topology: u64,
    occurrence: String,
    signal: Option<String>,
    /// For a module's pin, the pin's lead on the sheet, from its end to the
    /// body, and the words that say what its current is: `Current into out`.
    module_pin: Option<(Point, Point, String)>,
}

/// While the Probe tool is armed, a tag beside the pointer names what a click
/// there would add to the plot, `V(out)` or `I(R1)`, so a crowded drawing is
/// probed where the reader means; Command names the strip of its own it
/// gets. Nothing is named where a click would probe nothing, or while a
/// button is down.
pub(super) fn paint_probe_tag(
    painter: &egui::Painter,
    response: &egui::Response,
    state: &CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) {
    let ctx = painter.ctx();
    if state.model.schematic.session.editor.tool != Tool::Probe
        || ctx.input(|input| input.pointer.any_down())
    {
        return;
    }
    let Some(pointer) = response.hover_pos() else {
        return;
    };
    let Some(at) = probe_point(state, viewport, symbol_context, pointer) else {
        return;
    };
    let id = egui::Id::new("rspice.design.probe-tag");
    let topology = state.model.schematic.topology_version();
    let occurrence = state.model.workspace.content.occurrence_path().to_string();
    let held = ctx
        .data(|data| data.get_temp::<ProbeTag>(id))
        .filter(|tag| tag.at == at && tag.topology == topology && tag.occurrence == occurrence);
    let alt = ctx.input(|input| input.modifiers.alt);
    if alt {
        let power = power_probe_at(state, at, symbol_context);
        let label = match power {
            Some(Ok(power)) => power.display,
            Some(Err(_)) | None => return,
        };
        paint_tag(painter, pointer, label);
        return;
    }
    let tag = held.unwrap_or_else(|| {
        // A click outside the design the plan simulates probes nothing.
        let probe = probe_signal_at(state, at, symbol_context)
            .filter(|_| in_the_simulated_design(state.model));
        let module_pin = probe.as_ref().and_then(|probe| match probe {
            ComponentProbe::PinCurrent { pin, .. } => {
                module_pin_lead(state, at, pin, symbol_context)
                    .map(|(tip, inner)| (tip, inner, format!("Current into {pin}")))
            }
            _ => None,
        });
        let signal = probe.map(|signal| match signal {
            ComponentProbe::Voltage(net) => {
                let display = format!("V({net})");
                probe_spelling_for(state.model, &net, &display)
                    .map_or(display, |spelling| spelling.display().to_owned())
            }
            ComponentProbe::Current { drawn, .. } => format!("I({drawn})"),
            ComponentProbe::PinCurrent { drawn, pin, .. } => {
                format!("I({drawn}:{})", pin.to_ascii_lowercase())
            }
        });
        let tag = ProbeTag {
            at,
            topology,
            occurrence,
            signal,
            module_pin,
        };
        ctx.data_mut(|data| data.insert_temp(id, tag.clone()));
        tag
    });
    let Some(signal) = tag.signal else {
        return;
    };
    let label = match ProbePlot::for_click(ctx.input(|input| input.modifiers)) {
        ProbePlot::NewStrip => format!("{signal} on a new strip"),
        ProbePlot::Show | ProbePlot::Replace | ProbePlot::Toggle => signal,
    };
    match tag.module_pin {
        // A module's pin is lit where it runs, and its tag says in words what
        // the click adds before naming it.
        Some((tip, inner, words)) => {
            let t = crate::ui::tokens::Tokens::get(ctx);
            let tip = viewport.schematic_to_screen(tip);
            let inner = viewport.schematic_to_screen(inner);
            painter.line_segment([tip, inner], egui::Stroke::new(2.5, t.color.accent));
            painter.circle_filled(tip.lerp(inner, 0.5), 4.0, t.color.accent);
            paint_tag_explained(painter, pointer, &words, label);
        }
        None => paint_tag(painter, pointer, label),
    }
}

/// The lead of module pin `pin` that ends at `at`, on the sheet: its end,
/// and where it meets the body.
fn module_pin_lead(
    state: &CanvasParts<'_>,
    at: Point,
    pin: &str,
    symbol_context: &SchematicSymbolContext,
) -> Option<(Point, Point)> {
    let component = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| {
            component.kind == ComponentType::CellInstance
                && exact_pin(component, at, symbol_context).is_some_and(|found| found == pin)
        })?;
    let symbol = component
        .source_symbol()
        .or(symbol_context.resolved_symbol(component))?;
    let lead = symbol.connectable_pins().find(|lead| lead.name == pin)?;
    let placed = |point: Point| {
        let turned = component.transform_point(point);
        Point::new(
            component.pos.x.saturating_add(turned.x),
            component.pos.y.saturating_add(turned.y),
        )
    };
    Some((
        placed(symbol.effective_pin_offset(lead)),
        placed(symbol.pin_lead_inner(lead)),
    ))
}

/// The Probe tool's tag for a module's pin: what the click adds in words,
/// and under them the signal, `I(X1:out)`, faint in the mono face.
fn paint_tag_explained(painter: &egui::Painter, pointer: egui::Pos2, words: &str, signal: String) {
    let t = crate::ui::tokens::Tokens::get(painter.ctx());
    let words = painter.layout_no_wrap(
        words.to_owned(),
        crate::ui::theme::sans(
            crate::ui::tokens::FS_0,
            crate::ui::theme::FontWeight::Regular,
        ),
        t.color.text,
    );
    let signal = painter.layout_no_wrap(
        signal,
        crate::ui::theme::mono(
            crate::ui::tokens::FS_MICRO,
            crate::ui::theme::FontWeight::Regular,
        ),
        t.color.text_dim,
    );
    let pad = egui::vec2(8.0, 5.0);
    let gap = 2.0;
    let size = egui::vec2(
        words.size().x.max(signal.size().x),
        words.size().y + gap + signal.size().y,
    );
    let rect = egui::Rect::from_min_size(pointer + egui::vec2(14.0, 14.0), size + 2.0 * pad);
    painter.rect_filled(rect, 4.0, t.color.bg_elevated);
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, t.color.border_strong),
        egui::StrokeKind::Inside,
    );
    let words_height = words.size().y;
    painter.galley(rect.min + pad, words, t.color.text);
    painter.galley(
        rect.min + pad + egui::vec2(0.0, words_height + gap),
        signal,
        t.color.text_dim,
    );
}

/// The Probe tool's tag, `label`, just under and right of the pointer.
fn paint_tag(painter: &egui::Painter, pointer: egui::Pos2, label: String) {
    let t = crate::ui::tokens::Tokens::get(painter.ctx());
    let galley = painter.layout_no_wrap(
        label,
        crate::ui::theme::mono(
            crate::ui::tokens::FS_0,
            crate::ui::theme::FontWeight::Medium,
        ),
        t.color.text,
    );
    let pad = egui::vec2(4.0, 2.0);
    let rect =
        egui::Rect::from_min_size(pointer + egui::vec2(14.0, 14.0), galley.size() + 2.0 * pad);
    painter.rect_filled(rect, 3.0, t.color.bg_panel);
    painter.rect_stroke(
        rect,
        3.0,
        egui::Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + pad, galley, t.color.text);
}

/// The power a part absorbs, as an Alt-click with the Probe tool plots it.
struct PowerProbe {
    /// `P(R1)`, what the probe's tag reads.
    display: String,
    /// The analysis that holds the part's voltages and its current.
    on: rspice_results::result_presentation::AnalysisPresentationKey,
    expression: String,
}

/// The power of `across` volts at `current` amperes in an analysis of `kind`.
/// The values of an AC analysis are amplitudes, whose power is averaged over
/// a period; `None` where the analysis holds no voltages and currents whose
/// product is a power.
fn power_expression(
    kind: crate::state::AnalysisType,
    across: &str,
    current: &str,
) -> Option<String> {
    use crate::state::AnalysisType;
    match kind {
        AnalysisType::DcOp
        | AnalysisType::DcSweep
        | AnalysisType::Transient
        | AnalysisType::TransientNoise
        | AnalysisType::Pss => Some(format!("{across} * {current}")),
        AnalysisType::Ac => Some(format!("0.5 * real({across} * conj({current}))")),
        _ => None,
    }
}

/// What an Alt-click on a two-terminal part plots: the power it absorbs, from
/// its voltage across and the current the engine reads into its first
/// terminal ([`power_expression`]), both out of one analysis of the run. Each
/// operand is spelled as the plot names its trace. `None` where the part has
/// no such power: no part there, or one with more terminals or no one current.
fn power_probe_at(
    state: &CanvasParts<'_>,
    place: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<Result<PowerProbe, String>> {
    let Some(ProbeSubject::Part(part)) = probe_subject_at(state, place, symbol_context) else {
        return None;
    };
    if let Some(reason) = outside_the_simulated_design(state.model) {
        return Some(Err(format!("Nothing probed: {reason}.")));
    }
    let component = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == part)?;
    if !component.carries_one_current() {
        return None;
    }
    let terminals =
        component.terminal_positions_resolved(symbol_context.resolved_symbol(component));
    let [(pin_a, at_a), (pin_b, at_b)] = terminals.as_slice() else {
        return None;
    };
    let drawn = component.spice_instance_name();
    let display = format!("P({drawn})");
    let net = |pin: &str, at: Point| {
        live_terminal_probe_net_name(state, component.id, pin, at)
            .or_else(|| retained_probe_net_name(state, at))
    };
    let (Some(a), Some(b)) = (net(pin_a, *at_a), net(pin_b, *at_b)) else {
        return Some(Err(format!(
            "{display} is not plotted: a terminal of {drawn} is on no net."
        )));
    };
    let occurrence = state.model.workspace.content.occurrence_path();
    let current = OccurrenceProbeSpelling::for_element(
        &occurrence,
        'I',
        &drawn,
        &component.engine_element_name(),
    );
    let voltage = |net: &str| probe_spelling_for(state.model, net, &format!("V({net})"));
    let (Some(current), Ok(a), Ok(b)) = (current, voltage(&a), voltage(&b)) else {
        return Some(Err(format!(
            "{display} is not plotted: {}",
            unspellable_occurrence(&occurrence)
        )));
    };
    if state.model.simulation.active_run().is_none() {
        return Some(Err(
            "Nothing plotted: run the test first, then Alt-click a part for its power.".to_owned(),
        ));
    }
    if shown_run_is_stale(state.model) {
        return Some(Err(format!("{display} is not plotted: {STALE_RUN}.")));
    }
    let notations = crate::state::bus_notations(&state.model.workspace, &state.model.schematic);
    let mut missing = Vec::new();
    let mut held = Vec::new();
    let mut operand = |spelling: &OccurrenceProbeSpelling| -> Option<String> {
        if is_ground_voltage_expression(spelling.engine()) {
            return None;
        }
        match materialized_probe_trace(state.model, spelling.engine()) {
            Some(trace) => {
                held.push(trace.analysis_key());
                Some(notations.display(trace.source_name()).into_owned())
            }
            None => {
                missing.push(spelling.display().to_owned());
                Some(String::new())
            }
        }
    };
    let i = operand(&current).unwrap_or_default();
    let across = match (operand(&a), operand(&b)) {
        (Some(a), Some(b)) => format!("({a} - {b})"),
        (Some(a), None) => a,
        (None, Some(b)) => format!("-{b}"),
        (None, None) => {
            return Some(Err(format!(
                "{display} is 0: both terminals are on ground."
            )));
        }
    };
    if !missing.is_empty() {
        return Some(Err(format!(
            "{display} is not plotted: the last run does not hold {}. Probe them first, and run again.",
            missing.join(" and ")
        )));
    }
    let on = held[0];
    if held.iter().any(|other| *other != on) {
        return Some(Err(format!(
            "{display} is not plotted: the voltages and the current of {drawn} are in different analyses of the run."
        )));
    }
    let run = state.model.simulation.active_run()?;
    let kind = (run.analyses.iter())
        .find(|analysis| {
            on == rspice_results::result_presentation::AnalysisPresentationKey::new(
                run.dataset_id,
                analysis,
            )
        })?
        .analysis_type;
    let Some(expression) = power_expression(kind, &across, &i) else {
        return Some(Err(format!(
            "{display} is not plotted: power is read from an operating point, a DC sweep, a transient or an AC analysis."
        )));
    };
    Some(Ok(PowerProbe {
        display,
        on,
        expression,
    }))
}

/// An Alt-click with the Probe tool on a part: plot the power it absorbs
/// as an expression on the view of the analysis that holds its values, as a
/// two-net probe plots the voltage between two nets. It reads what the run
/// holds and writes nothing.
fn probe_power(state: &mut CanvasParts<'_>, place: Point, symbol_context: &SchematicSymbolContext) {
    match power_probe_at(state, place, symbol_context) {
        None => state.refuse_at_pointer(
            "No power there: Alt-click the body of a part with two terminals, such as a resistor or a source.",
        ),
        Some(Err(reason)) => state.refuse_at_pointer(reason),
        Some(Ok(PowerProbe { on, expression, .. })) => {
            state.workbench.outbox.push(PlotProbedDifference {
                on: DifferencePlot::Analysis(on),
                expression,
                saved: Vec::new(),
            });
        }
    }
}

/// The two ends of a two-net probe from `plus_at` to `minus_at`, each net
/// spelled as the run names it, or why letting go there probes nothing.
fn difference_ends(
    state: &CanvasParts<'_>,
    plus_at: Point,
    minus_at: Point,
    symbol_context: &SchematicSymbolContext,
) -> Result<(OccurrenceProbeSpelling, OccurrenceProbeSpelling), String> {
    let net_at = |at: Point| probe_voltage_at(state, at, symbol_context);
    let (Some(plus_net), Some(minus_net)) = (net_at(plus_at), net_at(minus_at)) else {
        return Err("Nothing probed: a two-net probe goes from one wire to another.".to_owned());
    };
    if plus_net.eq_ignore_ascii_case(&minus_net) {
        return Err(format!(
            "Both ends are on {plus_net}: end the drag on another net to probe the voltage between them."
        ));
    }
    let spelled = |net: &str| probe_spelling_for(state.model, net, &format!("V({net})"));
    match (spelled(&plus_net), spelled(&minus_net)) {
        (Ok(plus), Ok(minus)) => Ok((plus, minus)),
        (Err(reason), _) | (_, Err(reason)) => Err(format!("Nothing probed: {reason}.")),
    }
}

/// What a two-net probe dragged from `plus_at` to `minus_at` reads, as the
/// drag says it before the release: the voltage between the two nets, or
/// why letting go there probes nothing.
pub(super) fn difference_probe_readout(
    state: &CanvasParts<'_>,
    plus_at: Point,
    minus_at: Point,
    symbol_context: &SchematicSymbolContext,
) -> Result<String, String> {
    let (plus, minus) = difference_ends(state, plus_at, minus_at, symbol_context)?;
    let ground =
        |spelling: &OccurrenceProbeSpelling| is_ground_voltage_expression(spelling.engine());
    Ok(if ground(&minus) {
        plus.display().to_owned()
    } else if ground(&plus) {
        format!("\u{2212}{}", minus.display())
    } else {
        format!("{} \u{2212} {}", plus.display(), minus.display())
    })
}

/// A two-net probe from `plus` to `minus`: the voltage between the nets
/// under each end, `V(a) - V(b)`, goes on the plot as an expression, each
/// net spelled as the plot names its trace. A run that holds both nets is
/// only looked at. On a view that may write the design, an end whose net the
/// run lacks keeps a marker with its sign, which saves its net for the next
/// run; the difference stays on the shown run's view, or with no run shown
/// waits for the plan's next run, and plots once a run holds both nets.
/// Ground at the minus end is a probe of the other net, with its marker;
/// ground at the plus end reads the other net negated. Returns the markers
/// kept with their signs, or `None` when nothing was probed.
/// What it saves and its flags are one step, which one Undo takes back.
pub(super) fn probe_difference(
    state: &mut CanvasParts<'_>,
    plus_at: Point,
    minus_at: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<Vec<u64>> {
    crate::state::one_undo_step(|| probe_difference_steps(state, plus_at, minus_at, symbol_context))
}

fn probe_difference_steps(
    state: &mut CanvasParts<'_>,
    plus_at: Point,
    minus_at: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<Vec<u64>> {
    use crate::state::DifferenceEnd;

    let (plus, minus) = match difference_ends(state, plus_at, minus_at, symbol_context) {
        Ok(ends) => ends,
        Err(refusal) => {
            state.refuse_at_pointer(refusal);
            return None;
        }
    };
    let read_only = state.schematic_edit_read_only();
    let ground =
        |spelling: &OccurrenceProbeSpelling| is_ground_voltage_expression(spelling.engine());
    // The difference to ground is the plus net's own voltage, which the run
    // already names: a single net's probe, marker and all.
    if ground(&minus) {
        let outcome = probe_request(read_only)(state, &plus, ProbePlot::Show);
        finish_probe(state, plus_at, &plus, outcome, read_only);
        return Some(Vec::new());
    }
    let ends = [
        (plus_at, &plus, DifferenceEnd::Plus),
        (minus_at, &minus, DifferenceEnd::Minus),
    ];
    let traces = ends.map(|(_, spelling, _)| {
        (!ground(spelling))
            .then(|| materialized_probe_trace(state.model, spelling.engine()))
            .flatten()
    });
    // Each net reads as the plot names its trace: the run's name for it, in
    // the case the drawing writes it, so `V(PA) - V(PB)` stands beside the
    // traces `V(PA)` and `V(PB)`.
    let notations = crate::state::bus_notations(&state.model.workspace, &state.model.schematic);
    let operand = |index: usize| {
        let name = traces[index]
            .as_ref()
            .map_or_else(|| ends[index].1.engine(), |trace| trace.source_name());
        notations.display(name).into_owned()
    };
    let expression = if ground(&plus) {
        format!("-{}", operand(1))
    } else {
        format!("{} - {}", operand(0), operand(1))
    };
    let missing: Vec<&OccurrenceProbeSpelling> = ends
        .iter()
        .zip(&traces)
        .filter(|((_, spelling, _), trace)| !ground(spelling) && trace.is_none())
        .map(|((_, spelling, _), _)| *spelling)
        .collect();
    // The difference goes on the analysis its nets' traces come from, as a
    // single net's probe follows its trace there: two nets the run holds
    // only in different analyses have no difference to plot.
    let held = traces
        .each_ref()
        .map(|trace| trace.as_ref().map(|trace| trace.analysis_key()));
    let held = match held {
        [Some(plus_on), Some(minus_on)] if plus_on != minus_on => {
            state.refuse_at_pointer(format!(
                "{expression} is not plotted: {} and {} are in different analyses of the run.",
                plus.display(),
                minus.display()
            ));
            return None;
        }
        [Some(on), _] | [None, Some(on)] => Some(on),
        [None, None] => None,
    };
    // A run of the drawing before its last edit holds nothing to plot the
    // difference on: it waits for the plan's next run.
    let stale = shown_run_is_stale(state.model);
    let shown = held
        .or_else(|| shown_analysis(state.model))
        .filter(|_| !stale);
    if read_only {
        // A view that may not write the design plots what the run holds.
        match shown.filter(|_| missing.is_empty()) {
            Some(analysis) => state.workbench.outbox.push(PlotProbedDifference {
                on: DifferencePlot::Analysis(analysis),
                expression,
                saved: Vec::new(),
            }),
            None if stale => {
                state.refuse_at_pointer(format!("{expression} is not plotted: {STALE_RUN}."));
                return None;
            }
            None => {
                state.refuse_at_pointer(format!(
                    "{expression} is not plotted: the last run does not hold {}.",
                    missing
                        .iter()
                        .map(|spelling| spelling.display())
                        .collect::<Vec<_>>()
                        .join(" and ")
                ));
                return None;
            }
        }
        return Some(Vec::new());
    }
    let on = match shown {
        Some(analysis) => DifferencePlot::Analysis(analysis),
        None => match state.model.sim_setup.stable_analysis_plan() {
            Ok(plan) => DifferencePlot::NextRunOf(plan.id()),
            Err(reason) => {
                state.refuse_at_pointer(format!("{expression} is not plotted: {reason}"));
                return None;
            }
        },
    };
    // Both nets in the run: looking writes nothing.
    if missing.is_empty() {
        state.workbench.outbox.push(PlotProbedDifference {
            on,
            expression,
            saved: Vec::new(),
        });
        return Some(Vec::new());
    }
    // A net the run lacks is saved for the next run, and its end keeps a
    // marker that owns the output, as a single net's flag does, so the net
    // is saved for as long as the marker stands. Before any run, a net the
    // save choice keeps anyway keeps the marker alone.
    let before_any_run = state.model.simulation.active_run().is_none();
    let mut saved = Vec::new();
    for spelling in &missing {
        if before_any_run && save_choice_keeps_voltage(state.model, spelling.engine()) {
            continue;
        }
        match ensure_plan_probe_output(state, spelling, SavedOutputOrigin::SchematicProbe) {
            Ok(_) => saved.push(spelling.display().to_owned()),
            Err(reason) => {
                state.refuse_at_pointer(format!("{expression} is not plotted: {reason}"));
                return None;
            }
        }
    }
    let unsaved: Vec<String> = missing
        .iter()
        .map(|spelling| spelling.engine().to_owned())
        .collect();
    state
        .model
        .schematic
        .begin_operation("probe the voltage between two nets");
    let mut kept = Vec::new();
    for (at, spelling, end) in ends {
        if ground(spelling) || !unsaved.iter().any(|engine| engine == spelling.engine()) {
            continue;
        }
        let binding = current_probe_output_binding(state, spelling.engine());
        match retain_probe_flag(state, at, Some(spelling), binding) {
            Ok(id) => {
                state.model.schematic.mark_probe_difference_end(id, end);
                kept.push(id);
            }
            Err(reason) => state.prompt_warning(format!("Probe marker not kept: {reason}")),
        }
    }
    state.model.schematic.end_operation();
    state.sync_active_schematic_to_workspace();
    state.workbench.outbox.push(PlotProbedDifference {
        on,
        expression,
        saved,
    });
    Some(kept)
}

/// The shown run's analysis, as the results workspace keys it.
fn shown_analysis(
    model: &Model,
) -> Option<rspice_results::result_presentation::AnalysisPresentationKey> {
    let run = model.simulation.active_run()?;
    let analysis = model.simulation.active_analysis()?;
    Some(
        rspice_results::result_presentation::AnalysisPresentationKey::new(run.dataset_id, analysis),
    )
}

/// The context menu's Probe row. On a wire or a part it probes that object
/// where the menu was opened, as a Probe-tool click there does, so the trace
/// comes with no second click; on the bare canvas it arms the Probe tool.
pub(super) fn probe_context_target(
    state: &mut CanvasParts<'_>,
    target: crate::workbench::app_state::ContextTarget,
    click_pos: Point,
    symbol_context: &SchematicSymbolContext,
) {
    use crate::workbench::app_state::ContextTarget;
    let (position, subject) = match target {
        ContextTarget::Canvas => {
            state.model.schematic.arm_tool(Tool::Probe);
            return;
        }
        // The menu opens within a few pixels of the wire; the marker goes on
        // the wire itself so it binds to what was probed.
        ContextTarget::Wire(wire_id) => {
            let on_wire = state
                .model
                .schematic
                .document()
                .wires
                .iter()
                .find(|wire| wire.id == wire_id)
                .and_then(|wire| wire.closest_point(click_pos))
                .map_or(click_pos, |(point, _)| point);
            (on_wire, ProbeSubject::Wire(wire_id))
        }
        ContextTarget::Component(part) | ContextTarget::Pin(part) => {
            (click_pos, ProbeSubject::Part(part))
        }
    };
    // A menu row adds to the plot, as a click does.
    probe_subject(
        state,
        position,
        Some(subject),
        symbol_context,
        ProbePlot::Show,
    );
}

/// What a Probe-tool click at `grid_pos` lands on: a part's pin end first,
/// though a wire ends there too, then a wire, then a part's body.
/// The pin menu's Probe voltage: the voltage of the net the pin of the
/// part right-clicked at `at` is on, saved and flagged as a wire's probe is.
pub(super) fn probe_pin_voltage(
    state: &mut CanvasParts<'_>,
    at: Point,
    symbol_context: &SchematicSymbolContext,
) {
    use crate::workbench::app_state::ContextTarget;
    let Some((ContextTarget::Pin(part), _)) = state.design.interaction.context_target else {
        return;
    };
    probe_subject(
        state,
        at,
        Some(ProbeSubject::PinVoltage(part)),
        symbol_context,
        ProbePlot::Show,
    );
}

fn probe_subject_at(
    state: &CanvasParts<'_>,
    grid_pos: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<ProbeSubject> {
    let components = state
        .design_view()
        .objects_on_active_sheet(&state.model.schematic.document().components, |item| item.id);
    if let Some(component) = components
        .iter()
        .find(|component| exact_pin(component, grid_pos, symbol_context).is_some())
    {
        return Some(ProbeSubject::Part(component.id));
    }
    if let Some(wire_id) = state.design_view().active_wire_at(grid_pos) {
        return Some(ProbeSubject::Wire(wire_id));
    }
    symbol_context
        .component_at_resolved_symbol(components.as_ref(), grid_pos)
        .map(ProbeSubject::Part)
}

/// The net whose voltage a probe end at `at` names: the wire's under it, else
/// the net of the pin that ends there.
fn probe_voltage_at(
    state: &CanvasParts<'_>,
    at: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<String> {
    if let Some(wire_id) = state.design_view().active_wire_at(at) {
        return live_wire_probe_net_name(state, wire_id)
            .or_else(|| retained_probe_net_name(state, at));
    }
    let components = state
        .design_view()
        .objects_on_active_sheet(&state.model.schematic.document().components, |item| item.id);
    components
        .iter()
        .find_map(|component| pin_voltage(state, component.id, at, symbol_context))
}

/// Probe `subject` at `grid_pos`: what it saves for the next run and the flag
/// that says so are one step, which one Undo takes back.
fn probe_subject(
    state: &mut CanvasParts<'_>,
    grid_pos: Point,
    subject: Option<ProbeSubject>,
    symbol_context: &SchematicSymbolContext,
    plot: ProbePlot,
) {
    crate::state::one_undo_step(|| {
        probe_subject_steps(state, grid_pos, subject, symbol_context, plot);
    });
}

fn probe_subject_steps(
    state: &mut CanvasParts<'_>,
    grid_pos: Point,
    subject: Option<ProbeSubject>,
    symbol_context: &SchematicSymbolContext,
    plot: ProbePlot,
) {
    if let Some(reason) = outside_the_simulated_design(state.model) {
        state.refuse_at_pointer(format!("Nothing probed: {reason}."));
        return;
    }
    // A read-only view writes neither its drawing nor the plan: a probe there
    // plots what the last run holds and keeps no marker.
    let read_only = state.schematic_edit_read_only();
    if !read_only && let Err(reason) = probe_edit_identity_is_current(state) {
        state.refuse_at_pointer(format!("Probe not placed: {reason}"));
        return;
    }
    let request = probe_request(read_only);

    let net = match subject {
        Some(ProbeSubject::Wire(wire_id)) => Some((
            live_wire_probe_net_name(state, wire_id)
                .or_else(|| retained_probe_net_name(state, grid_pos)),
            "wire",
        )),
        Some(ProbeSubject::PinVoltage(part)) => {
            Some((pin_voltage(state, part, grid_pos, symbol_context), "pin"))
        }
        _ => None,
    };
    if let Some((net, what)) = net {
        if let Some(net_name) = net {
            log::info!("Probe: clicked net '{}' at {:?}", net_name, grid_pos);

            // The net's wires take its trace's colour while it is plotted,
            // so the probe lights nothing else.
            let display = format!("V({net_name})");
            let (spelling, outcome) =
                commit_probe_request(state, &net_name, &display, request, plot);
            finish_probe(state, grid_pos, &spelling, outcome, read_only);
        } else {
            log::info!(
                "Probe: {what} at {:?} has no unambiguous live or retained net identity",
                grid_pos
            );
            state.refuse_at_pointer(format!(
                "Nothing probed: this {what} does not resolve to one net."
            ));
        }
    } else {
        // A probe is always on a signal: a click on the bare sheet places
        // nothing, and the status line says what to click.
        let Some(ProbeSubject::Part(comp_id)) = subject else {
            state.refuse_at_pointer("Nothing probed: click a wire, a pin or a part to probe it.");
            return;
        };
        handle_component_probe(state, comp_id, grid_pos, symbol_context, read_only, plot);
    }
}

type ProbeRequest =
    fn(&mut CanvasParts<'_>, &OccurrenceProbeSpelling, ProbePlot) -> ProbeSignalOutcome;

/// What a probe at `place` measures, as a Probe-tool click there resolves
/// it: the net of the wire under it, the voltage at an exact pin, or the
/// current of the part under it. `None` when no signal is there.
fn probe_signal_at(
    state: &CanvasParts<'_>,
    place: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<ComponentProbe> {
    match probe_subject_at(state, place, symbol_context)? {
        ProbeSubject::Wire(wire_id) => live_wire_probe_net_name(state, wire_id)
            .or_else(|| retained_probe_net_name(state, place))
            .map(ComponentProbe::Voltage),
        ProbeSubject::Part(part) => component_probe_expression(state, part, place, symbol_context),
        ProbeSubject::PinVoltage(part) => {
            pin_voltage(state, part, place, symbol_context).map(ComponentProbe::Voltage)
        }
    }
}

/// Ask for what `probe` measures through `request`.
fn commit_signal(
    state: &mut CanvasParts<'_>,
    probe: &ComponentProbe,
    request: ProbeRequest,
    plot: ProbePlot,
) -> (OccurrenceProbeSpelling, ProbeSignalOutcome) {
    match probe {
        ComponentProbe::Voltage(net) => {
            commit_probe_request(state, net, &format!("V({net})"), request, plot)
        }
        ComponentProbe::Current { drawn, engine } => {
            commit_element_current(state, drawn, engine, request, plot)
        }
        ComponentProbe::PinCurrent {
            drawn,
            engine,
            pin,
            quantity,
        } => commit_pin_current(state, drawn, engine, pin, quantity, request, plot),
    }
}

/// The probe markers a floating Paste or Duplicate carries, and where each
/// lands if the copy is placed now.
///
/// The drawing pastes no probe: a copy keeping the original's expression
/// would measure the original's signal. Each marker is probed again where it
/// lands instead, as a Probe-tool click there would, and keeps no marker
/// where no signal is under it. The two ends of a two-net probe, copied
/// together, are probed again as one, as a two-net drag between them would.
pub(super) struct PastedProbes {
    /// Where each marker lands, and the end of a two-net probe it is.
    places: Vec<(Point, Option<crate::state::DifferenceEnd>)>,
    /// The copy holds nothing but these markers.
    alone: bool,
    /// "Pasted" or "Duplicated", for the line the placement answers with.
    verb: &'static str,
}

impl PastedProbes {
    /// The markers of the copy floating in `floating`, or `None` when it
    /// carries none or would be cancelled rather than placed.
    pub(super) fn of(
        floating: &Option<
            crate::workbench::app::dialogs::selection::commands::floating::FloatingPaste,
        >,
        model: &Model,
    ) -> Option<Self> {
        use crate::workbench::app::dialogs::selection::commands::floating::FloatingPasteOrigin;
        let copy = floating.as_ref()?;
        if copy.objects.probes.is_empty()
            || crate::workbench::app::floating_paste_scope(floating, model).is_err()
        {
            return None;
        }
        // The paste moves every object by its anchor less the copy's origin.
        let (at, origin) = (copy.at(), copy.objects.origin);
        let offset = Point::new(at.x.saturating_sub(origin.x), at.y.saturating_sub(origin.y));
        Some(Self {
            places: copy
                .objects
                .probes
                .iter()
                .map(|probe| {
                    let place = Point::new(
                        probe.position.x.saturating_add(offset.x),
                        probe.position.y.saturating_add(offset.y),
                    );
                    (place, probe.difference_end)
                })
                .collect(),
            alone: copy.objects.count() == copy.objects.probes.len(),
            verb: match copy.origin {
                FloatingPasteOrigin::Paste => "Pasted",
                FloatingPasteOrigin::Duplicate { .. } => "Duplicated",
            },
        })
    }

    /// Probe each place once the rest of the copy has landed (`placed`),
    /// within the paste's own undo step. The markers kept join the paste's
    /// selection, and the status line adds how many found no signal and how
    /// many ends of a two-net probe came without their other end; each of
    /// those probes its own net. The two markers one two-net probe lays down
    /// stand one after the other, plus first. Returns whether any marker was
    /// kept.
    pub(super) fn land(self, state: &mut CanvasParts<'_>, placed: bool) -> bool {
        // A paste that failed lands none of its probes either.
        if !placed && !self.alone {
            return false;
        }
        let paste_line = state
            .workbench
            .prompt
            .as_ref()
            .map(|line| line.text.clone());
        let mut selection = state.model.schematic.session.editor.selection.clone();
        let focus = state.design.interaction.schematic_keyboard_focus;
        let symbol_context = state.model.schematic_symbol_context();
        let mut kept = Vec::new();
        let (mut landed, mut lone_ends) = (0, 0);
        let mut places = self.places.iter().peekable();
        while let Some(&(place, end)) = places.next() {
            use crate::state::DifferenceEnd;
            if end == Some(DifferenceEnd::Plus)
                && let Some(&(minus, _)) =
                    places.next_if(|(_, next)| *next == Some(DifferenceEnd::Minus))
            {
                if let Some(markers) = probe_difference(state, place, minus, &symbol_context) {
                    kept.extend(markers);
                    landed += 2;
                }
                continue;
            }
            if let Some(id) = probe_pasted_place(state, place, &symbol_context) {
                kept.push(id);
                landed += 1;
                lone_ends += usize::from(end.is_some());
            }
        }
        let missed = self.places.len() - landed;

        if self.alone {
            selection.clear();
        }
        for id in &kept {
            selection.select_probe(*id);
        }
        state.model.schematic.session.editor.selection = selection;
        state.design.interaction.schematic_keyboard_focus = focus;

        let left_out = |count: usize| match count {
            1 => "1 probe landed on no signal and was left out.".to_owned(),
            count => format!("{count} probes landed on no signal and were left out."),
        };
        let mut line = match (self.alone, landed, missed) {
            (true, 0, _) => format!(
                "Nothing was {}: a probe goes on a wire, a pin or a part.",
                self.verb.to_lowercase()
            ),
            (true, 1, 0) => format!("{} 1 probe.", self.verb),
            (true, kept, 0) => format!("{} {kept} probes.", self.verb),
            (true, 1, missed) => format!("{} 1 probe. {}", self.verb, left_out(missed)),
            (true, kept, missed) => format!("{} {kept} probes. {}", self.verb, left_out(missed)),
            (false, _, 0) => paste_line.unwrap_or_default(),
            (false, _, missed) => match paste_line {
                Some(line) => format!("{line} {}", left_out(missed)),
                None => left_out(missed),
            },
        };
        let without_other_end = match lone_ends {
            0 => None,
            1 => Some("The other end of the two-net probe was not copied.".to_owned()),
            count => Some(format!(
                "The other ends of {count} two-net probes were not copied."
            )),
        };
        if let Some(note) = without_other_end {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&note);
        }
        if !line.is_empty() {
            state.prompt(line);
        }
        // Probes the copy carried that found no signal where they landed
        // raise one notice for the paste.
        match (self.alone, landed, missed) {
            (_, _, 0) => {}
            (true, 0, _) => state.model.report_warning(
                format!("Nothing {}", self.verb.to_lowercase()),
                "A probe goes on a wire, a pin or a part.",
            ),
            (_, _, missed) => state
                .model
                .report_warning("Probes left out", left_out(missed)),
        }
        !kept.is_empty()
    }
}

/// Probe `place` for a pasted marker, as a Probe-tool click there does, and
/// keep the marker on the signal under it. `None` when no signal is there.
fn probe_pasted_place(
    state: &mut CanvasParts<'_>,
    place: Point,
    symbol_context: &SchematicSymbolContext,
) -> Option<u64> {
    let signal = probe_signal_at(state, place, symbol_context)?;
    let (spelling, outcome) = commit_signal(state, &signal, keep_probe_signal, ProbePlot::Show);
    if matches!(
        outcome,
        ProbeSignalOutcome::Rejected { .. } | ProbeSignalOutcome::GroundReference
    ) {
        return None;
    }
    let binding = current_probe_output_binding(state, spelling.engine());
    retain_probe_flag(state, place, Some(&spelling), binding).ok()
}

/// How a probe asks for its signal: an editable view saves it for the next
/// run as well; a read-only view only plots what the last run holds.
fn probe_request(read_only: bool) -> ProbeRequest {
    if read_only {
        request_retained_probe_signal
    } else {
        request_probe_signal
    }
}

/// Report what a probe got and, when it had to save its signal for the next
/// run, keep a flag for it: the flag owns the saved output and says the
/// design saves the signal. A probe the last run answered leaves the drawing
/// as it was.
fn finish_probe(
    state: &mut CanvasParts<'_>,
    grid_pos: Point,
    spelling: &OccurrenceProbeSpelling,
    outcome: ProbeSignalOutcome,
    read_only: bool,
) {
    let retain_marker = !read_only
        && matches!(
            &outcome,
            ProbeSignalOutcome::SavedOutputCreated { .. }
                | ProbeSignalOutcome::SavedOutputAlreadyPresent { .. }
                | ProbeSignalOutcome::PlottedAfterNextRun
        );
    report_probe_outcome(state, spelling.display(), outcome);
    if retain_marker {
        let binding = current_probe_output_binding(state, spelling.engine());
        if let Err(reason) = retain_probe_flag(state, grid_pos, Some(spelling), binding) {
            state.prompt_warning(format!("Probe marker not kept: {reason}"));
        }
    }
}

fn handle_component_probe(
    state: &mut CanvasParts<'_>,
    comp_id: u64,
    grid_pos: Point,
    symbol_context: &SchematicSymbolContext,
    read_only: bool,
    plot: ProbePlot,
) {
    if let Some(component) = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|c| c.id == comp_id)
    {
        let comp_name = component.name.clone();
        log::info!(
            "Probe: clicked component '{}' ({})",
            comp_name,
            component.kind.display_name()
        );

        let on_pin = exact_pin(component, grid_pos, symbol_context).is_some();
        let Some(probe) = component_probe_expression(state, comp_id, grid_pos, symbol_context)
        else {
            state.refuse_at_pointer(if on_pin {
                format!(
                    "{comp_name} reports no current at this pin: probe its wire, or right-click the pin and choose Probe voltage."
                )
            } else {
                format!(
                    "{comp_name} has no single current there. Probe a pin or a wire, or add the lead current in Saved outputs."
                )
            });
            return;
        };

        let (spelling, outcome) = commit_signal(state, &probe, probe_request(read_only), plot);
        finish_probe(state, grid_pos, &spelling, outcome, read_only);
    }
}

/// A double-click on a wire or a junction shows its net: every conductor of
/// the net is selected and lit, as a Navigator net row selects it, and the
/// inspector opens on the net where it was closed. The net is the one the
/// deck gives the conductor, so two wire groups a label joins show as one.
fn show_conductor_net(state: &mut CanvasParts<'_>, target: PointerTarget) {
    let document = state.model.schematic.document();
    let wire_ids: Vec<u64> = match target {
        PointerTarget::Wire(id) => vec![id],
        PointerTarget::Junction(at) => document
            .wires
            .iter()
            .filter(|wire| wire.contains_point(at))
            .map(|wire| wire.id)
            .collect(),
        _ => return,
    };
    let nets = live_design_nets(state.model);
    let Some(net) = nets
        .iter()
        .find(|net| net.wire_ids.iter().any(|id| wire_ids.contains(id)))
    else {
        state
            .model
            .report_warning("Net not shown", "The design resolves no net for that wire.");
        return;
    };
    let editor = &mut state.model.schematic.session.editor;
    editor.selection.clear();
    for wire in &net.wire_ids {
        editor.selection.select_wire(*wire);
    }
    editor
        .net_highlight
        .highlight_named_wires(&net.name, net.wire_ids.iter().copied().collect());
    state.workbench.bring_inspector_forward();
    state.prompt(format!("Net {} is in the inspector.", net.name));
}

fn open_object_properties(
    state: &mut CanvasParts<'_>,
    hit: PointerHit,
    hit_radius: i32,
    symbol_context: &SchematicSymbolContext,
    ctx: &egui::Context,
    viewport: &Viewport,
    pointer_pos: egui::Pos2,
) {
    let target = pointer_target(
        state,
        hit,
        hit_radius,
        symbol_context,
        ctx,
        viewport,
        pointer_pos,
    );
    let selection = &mut state.model.schematic.session.editor.selection;
    match target {
        Some(PointerTarget::Component(id)) => selection.select_only_component(id),
        Some(PointerTarget::DesignNote(id)) => selection.select_only_design_note(id),
        Some(PointerTarget::DocumentationShape(id)) => {
            selection.select_only_documentation_shape(id)
        }
        Some(PointerTarget::Probe(id)) => selection.select_only_probe(id),
        Some(PointerTarget::NetLabel(id)) => selection.select_only_net_label(id),
        Some(PointerTarget::BusTap(id)) => selection.select_only_bus_tap(id),
        Some(PointerTarget::Bus(id)) => selection.select_only_bus(id),
        Some(PointerTarget::Junction(_)) | Some(PointerTarget::Wire(_)) | None => return,
    }
    crate::workbench::app::open_selected_object_properties_in(
        &mut state.design.property_form_parts(),
        state.model,
        state.workbench,
    );
}

#[cfg(test)]
mod tests;
