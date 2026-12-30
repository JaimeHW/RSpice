//! Validate move canvas requests and retain the app-owned undo transaction.

use super::{
    SchematicSymbolContext,
    parts::CanvasParts,
    requests::editor_request_source,
    selection_transform::{SelectionTransform, turn_selection_in_scope},
    sheet_visibility::{follow_net_labels_on_active_sheet, with_active_wire_topology},
    viewport::Viewport,
};
use crate::state::{Component, MoveSelectionMode, Point, Tool};
use crate::workbench::app::schematic::stale_arm::MOVE;
use crate::workbench::app::{armed_move_selection_authority, cancel_armed_move_selection_in};
use egui::{Response, Ui};
use rspice_design::schematic::movement::MoveSelectionError;
use rspice_schematic_editor::view::{
    move_interaction::{self, MoveInputRequest, MoveInputView},
    transform_input::TransformInputTransition,
};

/// How an armed Move or Stretch starts: the status bar's hint while either
/// is armed, and its prompt when a first click or drag misses the selection.
pub const START_FROM_THE_SELECTION: &str = "Drag the selection, or type dx dy";

pub(super) fn handle_armed_move_selection(
    ui: &Ui,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) {
    if state.application_modal_open()
        || state.model.schematic.session.editor.tool != Tool::MoveSelection
        || !state.design.move_selection.armed
    {
        return;
    }
    // A Move armed on a drawing that has changed since stops, and a notice
    // says why: the status line would be gone before the reader looked.
    if let Err(refusal) = armed_move_selection_authority(&state.design.move_selection, state.model)
    {
        let authority = state.design.move_selection.authority.as_ref();
        let notice = MOVE.stopped(authority, state.model, refusal);
        state.model.report_warning("Move cancelled", notice);
        cancel_armed_move_selection_in(&mut state.design.move_selection, state.model);
        return;
    }
    if let Some(transition) = move_interaction::input(
        ui,
        response,
        viewport,
        symbol_context,
        MoveInputView {
            design: state.design_view(),
            canvas: &state.design.move_selection.canvas,
            selection: &state.model.schematic.session.editor.selection,
            filter: state.design.schematic_selection_filter,
            snap_engine: &state.model.schematic.session.editor.snap_engine,
        },
        || state.model.sheet_text_variables(),
    ) {
        let request = capture(state, transition);
        apply(state, symbol_context, request);
    }
}

pub fn capture(state: &CanvasParts<'_>, transition: TransformInputTransition) -> MoveInputRequest {
    MoveInputRequest {
        source: editor_request_source(state),
        selection: state.model.schematic.session.editor.selection.clone(),
        generation: state.design.move_selection.generation,
        mode: state.design.move_selection.mode,
        transition,
    }
}

pub fn apply(
    state: &mut CanvasParts<'_>,
    symbols: &SchematicSymbolContext,
    request: MoveInputRequest,
) {
    let draft = &state.design.move_selection;
    if request.source != editor_request_source(state)
        || request.selection != state.model.schematic.session.editor.selection
        || request.generation != draft.generation
        || request.mode != draft.mode
        || request.transition.expected != draft.canvas
        || state.model.schematic.session.editor.tool != Tool::MoveSelection
        || !draft.armed
        || state.application_modal_open()
        || armed_move_selection_authority(&state.design.move_selection, state.model).is_err()
    {
        return;
    }
    state.design.move_selection.canvas = request.transition.next;
    if request.transition.missed {
        state.prompt(START_FROM_THE_SELECTION);
    }
    if request.transition.commit {
        commit_armed_move_selection(state, symbols);
    }
}

/// Carry the selection by `delta` and make the turns pressed while Move
/// carried it, about the middle of the selection, then settle what moved. The
/// preview and the commit both take this one route, so what floats under
/// the pointer is what lands. Returns whether anything moved or turned.
///
/// A connected Move lays the wires once, from where the parts were picked up
/// to where they are dropped, so nothing is joined on the way.
pub(super) fn carry_selection(
    schematic: &mut crate::state::SchematicState,
    scope: &crate::state::ActiveSheetTopology,
    symbol_context: &SchematicSymbolContext,
    delta: Point,
    mode: MoveSelectionMode,
    turns: &[SelectionTransform],
) -> Result<bool, MoveSelectionError> {
    let turn = |schematic: &mut crate::state::SchematicState, travel| {
        turn_selection_in_scope(schematic, scope, symbol_context, turns, travel)
            .map_err(MoveSelectionError::NetsChanged)
    };
    if mode == MoveSelectionMode::Connected && !turns.is_empty() {
        return turn(schematic, delta);
    }
    let mut changed = false;
    if delta != Point::origin() {
        let terminal_points = |component: &Component| symbol_context.terminal_points(component);
        let parts = schematic.session.editor.selection.components.clone();
        let carried = schematic.session.editor.selection.wires.clone();
        let before = schematic.before_move(terminal_points);
        changed =
            schematic.move_selection_with_mode_resolved(delta, mode, terminal_points, scope)?;
        if changed && mode == MoveSelectionMode::BreakConnections {
            // A pin moved inside a wire is connected there and owns a vertex.
            schematic.split_wires_under_pins(&parts, &carried, terminal_points, scope);
            let automatic_junctions = schematic.session.editor.automatic_junctions;
            schematic.cleanup_wire_topology_with_junction_policy(automatic_junctions, scope);
        } else if changed {
            schematic
                .settle_moved_selection(&before, &parts, terminal_points, scope)
                .map_err(MoveSelectionError::NetsChanged)?;
        }
    }
    if !turns.is_empty() {
        changed |= turn(schematic, Point::origin())?;
    }
    Ok(changed)
}

pub(super) fn commit_armed_move_selection(
    state: &mut CanvasParts<'_>,
    symbol_context: &SchematicSymbolContext,
) {
    if let Err(refusal) = armed_move_selection_authority(&state.design.move_selection, state.model)
    {
        let authority = state.design.move_selection.authority.as_ref();
        let notice = MOVE.stopped(authority, state.model, refusal);
        state.model.report_warning("Move cancelled", notice);
        cancel_armed_move_selection_in(&mut state.design.move_selection, state.model);
        return;
    }
    let delta = state.design.move_selection.canvas.preview_delta;
    let mode = state.design.move_selection.mode;
    let turns = state.design.move_selection.turns.clone();
    if delta == Point::origin() && turns.is_empty() {
        state.prompt("Nothing moved.");
        cancel_armed_move_selection_in(&mut state.design.move_selection, state.model);
        return;
    }
    state.model.schematic.begin_operation("move selection");
    // A wire end on another sheet can share a selected pin's coordinates;
    // the rubber band and its cleanup must not reach it.
    let movement = with_active_wire_topology(state.model, |schematic, scope| {
        carry_selection(schematic, scope, symbol_context, delta, mode, &turns)
    });
    match movement {
        Ok(true) => {
            follow_net_labels_on_active_sheet(state.model, symbol_context);
            let recorded = state.model.schematic.end_operation();
            state.sync_active_schematic_to_workspace();
            let count = state.model.schematic.live_movable_selection_count();
            let objects = if count == 1 {
                "1 object".to_owned()
            } else {
                format!("{count} objects")
            };
            state.prompt(if !recorded {
                "Nothing moved.".to_owned()
            } else if delta == Point::origin() {
                format!("Turned {objects} in place.")
            } else {
                format!(
                    "Moved {objects} by {} in {} mode.",
                    rspice_schematic_editor::view::transform_input::distance_label(
                        delta,
                        super::preview::sheet_shows_inches(state.model),
                    ),
                    mode.label(),
                )
            });
            cancel_armed_move_selection_in(&mut state.design.move_selection, state.model);
        }
        Ok(false) => {
            state.model.schematic.cancel_operation();
            state.prompt("Nothing moved.");
            cancel_armed_move_selection_in(&mut state.design.move_selection, state.model);
        }
        Err(error) => {
            state.model.schematic.cancel_operation();
            let (error, said) = match error {
                MoveSelectionError::NetsChanged(change) => {
                    let refusal = state.model.net_change_refusal(symbol_context, change);
                    (refusal.clone(), refusal)
                }
                error => (error.to_string(), format!("Move not committed: {error}")),
            };
            state.design.move_selection.canvas.preview_error = Some(error);
            state.design.move_selection.canvas.anchor = None;
            state.design.move_selection.canvas.preview_delta = Point::origin();
            state.prompt_warning(said);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::view::schematic_symbol_context;
    use crate::state::{Component, ComponentType, Wire};
    use crate::workbench::design::test_host::{DesignTestHost, canvas_facts, canvas_parts};
    use rspice_ui_kit::raster::HeadlessContext as _;
    fn arm_test_move(state: &mut DesignTestHost, mode: crate::state::MoveSelectionMode) {
        state.design.move_selection.mode = mode;
        crate::workbench::app::arm_move_selection_in(
            &mut state.design.move_selection,
            &mut state.design.stretch_selection,
            &mut state.design.array_selection,
            &mut state.model,
        );
        assert!(state.design.move_selection.armed);
    }
    #[test]
    fn armed_move_commits_once_syncs_workspace_and_retains_selection() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        let terminal = state.model.schematic.document().components[0].terminal_positions()[0].1;
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::segment(2, terminal, Point::new(20, 0)));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(1);
        state.model.schematic.init_undo_history();
        arm_test_move(&mut state, crate::state::MoveSelectionMode::Connected);
        state.design.move_selection.canvas.preview_delta = Point::origin();
        let symbols = schematic_symbol_context(&state);

        let ctx = egui::Context::default();
        for commit in [false, true] {
            let events = if commit {
                [egui::Key::ArrowDown, egui::Key::Enter]
                    .into_iter()
                    .map(|key| egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let _ = ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let bounds = ui.max_rect();
                        let response = ui.interact(
                            bounds,
                            egui::Id::new("move-canvas"),
                            // accessibility-pointer-shim: synthetic input for the move handler test.
                            egui::Sense::click_and_drag(),
                        );
                        if !commit {
                            response.request_focus();
                        }
                        let viewport = Viewport {
                            offset: egui::Pos2::ZERO,
                            zoom: 1.0,
                            bounds,
                        };
                        handle_armed_move_selection(
                            ui,
                            &response,
                            &mut canvas_parts(&mut state),
                            &viewport,
                            &symbols,
                        );
                    });
                },
            );
        }

        assert_eq!(
            state.model.schematic.document().components[0].pos,
            Point::new(0, 10)
        );
        assert_eq!(
            state.model.schematic.document().wires[0].points[0],
            Point::new(terminal.x, terminal.y + 10)
        );
        assert_eq!(
            state.model.schematic.undo_description(),
            Some("move selection")
        );
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(1)
        );
        assert_eq!(state.model.schematic.session.editor.tool, Tool::Select);
        assert!(!state.design.move_selection.armed);
        assert_eq!(
            state
                .model
                .workspace
                .active_schematic()
                .expect("active workspace buffer")
                .document()
                .components[0]
                .pos,
            Point::new(0, 10)
        );
        assert!(state.model.schematic.undo());
        assert_eq!(
            state.model.schematic.document().components[0].pos,
            Point::origin()
        );
        assert!(
            !state.model.schematic.can_undo(),
            "the gesture owns one undo record"
        );
    }
    /// Sheet 2's wire ends where R1's pin sits on Sheet 1. Moving R1 carries
    /// its own wiring; the other sheet's wire end stays where it was drawn.
    #[test]
    fn moving_a_part_leaves_another_sheets_wire_end_in_place() {
        let mut state = crate::schematic::view::sheet_visibility::two_sheet_host(&[1], &[20]);
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        let terminal = state.model.schematic.document().components[0].terminal_positions()[0].1;
        let hidden = Wire::segment(20, terminal, Point::new(terminal.x - 40, terminal.y));
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(hidden.clone());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(1);
        state.model.schematic.init_undo_history();
        arm_test_move(&mut state, crate::state::MoveSelectionMode::Connected);
        state.design.move_selection.canvas.preview_delta = Point::new(0, 10);
        let symbols = schematic_symbol_context(&state);

        commit_armed_move_selection(&mut canvas_parts(&mut state), &symbols);

        assert_eq!(
            state.model.schematic.document().components[0].pos,
            Point::new(0, 10)
        );
        assert_eq!(state.model.schematic.document().wires, vec![hidden]);
    }

    /// R1 (id 1) at the origin and R2 (id 2) touching it pin to pin on its
    /// right, with no wire. Returns the pin they share.
    fn abutting_resistors(state: &mut DesignTestHost) -> Point {
        let probe = Component::new(0, ComponentType::Resistor, Point::origin());
        let left = probe.terminal_positions()[0].1;
        let right = probe.terminal_positions()[1].1;
        let pitch = Point::new(right.x - left.x, right.y - left.y);
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .extend([
                Component::new(1, ComponentType::Resistor, Point::origin()),
                Component::new(2, ComponentType::Resistor, pitch),
            ]);
        right
    }

    /// Two parts touching pin to pin are one node with no wire. Moving one
    /// off the other keeps them one node: a square wire runs from the pin
    /// that stayed to the pin that moved, in the move's one undo step.
    #[test]
    fn moving_a_part_off_a_pin_it_touched_wires_the_two_pins() {
        let mut state = DesignTestHost::default();
        let pin = abutting_resistors(&mut state);
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(2);
        state.model.schematic.init_undo_history();
        arm_test_move(&mut state, crate::state::MoveSelectionMode::Connected);
        state.design.move_selection.canvas.preview_delta = Point::new(30, 20);
        let symbols = schematic_symbol_context(&state);

        commit_armed_move_selection(&mut canvas_parts(&mut state), &symbols);

        let moved = Point::new(pin.x + 30, pin.y + 20);
        let wires = &state.model.schematic.document().wires;
        assert!(
            wires.iter().any(|wire| wire.is_orthogonal()
                && wire.points.first() == Some(&pin)
                && wire.points.last() == Some(&moved)),
            "{wires:?}"
        );
        assert!(state.model.schematic.undo());
        assert!(state.model.schematic.document().wires.is_empty());
    }

    /// The part R2 touched is on Sheet 2. Moving R2 on Sheet 1 wires
    /// nothing back to it: the two never touched on one page.
    #[test]
    fn moving_a_part_off_another_sheets_pin_draws_no_wire() {
        let mut state = crate::schematic::view::sheet_visibility::two_sheet_host(&[2], &[1]);
        abutting_resistors(&mut state);
        let start = state.model.schematic.document().components[1].pos;
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(2);
        state.model.schematic.init_undo_history();
        arm_test_move(&mut state, crate::state::MoveSelectionMode::Connected);
        state.design.move_selection.canvas.preview_delta = Point::new(30, 20);
        let symbols = schematic_symbol_context(&state);

        commit_armed_move_selection(&mut canvas_parts(&mut state), &symbols);

        assert_eq!(
            state.model.schematic.document().components[1].pos,
            Point::new(start.x + 30, start.y + 20),
            "the move ran"
        );
        assert!(state.model.schematic.document().wires.is_empty());
    }

    /// The preview shows what the commit will do, so it runs with the other
    /// sheets out of reach too: Sheet 2's wire end on the part's pin
    /// coordinates neither follows the preview nor refuses it.
    #[test]
    fn the_move_preview_leaves_another_sheets_wire_end_in_place() {
        let mut state = crate::schematic::view::sheet_visibility::two_sheet_host(&[1], &[20]);
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        let terminal = state.model.schematic.document().components[0].terminal_positions()[0].1;
        let hidden = Wire::segment(20, terminal, Point::new(terminal.x - 40, terminal.y));
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(hidden.clone());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(1);
        let symbols = schematic_symbol_context(&state);

        let (candidate, result) = crate::schematic::view::preview::move_preview_candidate(
            &canvas_facts(&state),
            &symbols,
            Point::new(0, 10),
            crate::state::MoveSelectionMode::Connected,
        );

        assert_eq!(result, Ok(true));
        assert_eq!(candidate.document().wires, vec![hidden]);
    }

    /// R1 alone at the origin, selected, with Move armed and the undo
    /// history at its start.
    fn carried_resistor() -> DesignTestHost {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(1);
        state.model.schematic.init_undo_history();
        arm_test_move(&mut state, crate::state::MoveSelectionMode::Connected);
        state
    }

    /// R pressed while Move carries a part turns what floats and leaves
    /// the sheet alone, so the move carries on; the turn lands with the move,
    /// where the preview showed it, and one undo puts the part back where it
    /// was, unturned.
    #[test]
    fn a_turn_made_while_move_carries_lands_with_the_move_as_one_undo_step() {
        use crate::schematic::view::shelf_drag::{PlacementTransform, turn_what_floats};
        use crate::state::Rotation;

        let mut state = carried_resistor();
        let before = state.model.schematic.document().components[0].clone();

        assert!(turn_what_floats(
            &mut canvas_parts(&mut state),
            PlacementTransform::RotateClockwise
        ));

        assert_eq!(
            state.model.schematic.document().components[0],
            before,
            "the sheet is not touched while the turn floats"
        );
        assert!(!state.model.schematic.can_undo());
        assert!(state.design.move_selection.armed, "the move carries on");
        assert!(
            armed_move_selection_authority(&state.design.move_selection, &state.model).is_ok(),
            "the next frame does not cancel the move"
        );

        state.design.move_selection.canvas.preview_delta = Point::new(40, 20);
        let symbols = schematic_symbol_context(&state);
        let (preview, result) = crate::schematic::view::preview::move_preview_candidate(
            &canvas_facts(&state),
            &symbols,
            Point::new(40, 20),
            crate::state::MoveSelectionMode::Connected,
        );
        assert_eq!(result, Ok(true));
        commit_armed_move_selection(&mut canvas_parts(&mut state), &symbols);

        let landed = &state.model.schematic.document().components[0];
        assert_eq!(landed.rotation, Rotation::R90);
        assert_ne!(landed.pos, before.pos);
        assert_eq!(
            landed,
            &preview.document().components[0],
            "the part lands where the preview showed it"
        );
        assert!(!state.design.move_selection.armed);
        assert!(state.model.schematic.undo());
        assert_eq!(state.model.schematic.document().components[0], before);
        assert!(
            !state.model.schematic.can_undo(),
            "the move and its turn are one undo step"
        );
    }

    /// A turn with no travel still lands, in place, as the Move's one step.
    #[test]
    fn a_move_that_only_turned_lands_the_turn() {
        use crate::state::Rotation;

        let mut state = carried_resistor();
        state
            .design
            .move_selection
            .turns
            .push(crate::schematic::view::selection_transform::SelectionTransform::RotateClockwise);
        let symbols = schematic_symbol_context(&state);

        commit_armed_move_selection(&mut canvas_parts(&mut state), &symbols);

        assert_eq!(
            state.model.schematic.document().components[0].rotation,
            Rotation::R90
        );
        assert_eq!(
            state.model.schematic.undo_description(),
            Some("move selection")
        );
    }

    /// The Move preview floats a turned part's label reading the way the
    /// commit lands it: away from the pin it stands on, not the way it read
    /// before the turn.
    #[test]
    fn the_move_preview_turns_a_label_as_the_commit_will() {
        use rspice_design::schematic::net_label::NetLabelSide;

        // R1 at the origin with "in" on its left end, reading left, selected
        // with Move armed and one clockwise turn floating.
        let mut state = DesignTestHost::default();
        let part = Component::new(1, ComponentType::Resistor, Point::origin());
        let left = part
            .terminal_positions()
            .into_iter()
            .map(|(_, end)| end)
            .min_by_key(|end| end.x)
            .expect("the resistor's ends");
        let mut label = crate::state::NetLabel::new(2, left, "in".to_owned());
        label.side = NetLabelSide::Left;
        let document = state.model.schematic.document_mut_for_test();
        document.components.push(part);
        document.net_labels.push(label);
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(1);
        state.model.schematic.init_undo_history();
        arm_test_move(&mut state, crate::state::MoveSelectionMode::Connected);
        state
            .design
            .move_selection
            .turns
            .push(crate::schematic::view::selection_transform::SelectionTransform::RotateClockwise);
        let symbols = schematic_symbol_context(&state);

        let (preview, result) = crate::schematic::view::preview::move_preview_candidate(
            &canvas_facts(&state),
            &symbols,
            Point::origin(),
            crate::state::MoveSelectionMode::Connected,
        );
        assert_eq!(result, Ok(true));
        let floated = preview.document().net_labels[0].clone();
        assert_ne!(floated.side, NetLabelSide::Left, "the label turned");
        commit_armed_move_selection(&mut canvas_parts(&mut state), &symbols);

        assert_eq!(
            state.model.schematic.undo_description(),
            Some("move selection"),
            "the Move landed"
        );
        assert_eq!(
            state.model.schematic.document().net_labels[0],
            floated,
            "the label lands as it floated"
        );
    }

    /// Esc during a Move puts everything back as it was: the place and the
    /// turn the Move carried. Nothing reaches the undo history.
    #[test]
    fn cancelling_a_move_drops_the_turns_it_carried() {
        use crate::schematic::view::shelf_drag::{PlacementTransform, turn_what_floats};

        let mut state = carried_resistor();
        let before = state.model.schematic.document().components[0].clone();
        assert!(turn_what_floats(
            &mut canvas_parts(&mut state),
            PlacementTransform::ToggleHorizontalMirror
        ));
        state.design.move_selection.canvas.preview_delta = Point::new(40, 10);

        cancel_armed_move_selection_in(&mut state.design.move_selection, &mut state.model);

        assert_eq!(state.model.schematic.document().components[0], before);
        assert!(!state.model.schematic.can_undo());
        assert!(state.design.move_selection.turns.is_empty());
    }

    #[test]
    fn cancelling_armed_move_preserves_geometry_selection_and_history() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(1);
        state.model.schematic.init_undo_history();
        arm_test_move(&mut state, crate::state::MoveSelectionMode::Shove);
        state.design.move_selection.canvas.preview_delta = Point::new(40, 10);

        cancel_armed_move_selection_in(&mut state.design.move_selection, &mut state.model);

        assert_eq!(
            state.model.schematic.document().components[0].pos,
            Point::origin()
        );
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(1)
        );
        assert_eq!(state.model.schematic.session.editor.tool, Tool::Select);
        assert!(!state.model.schematic.can_undo());
    }

    /// Move armed over R1 and Stretch armed over a wire segment each wait
    /// for the selection to be grabbed. A first click, then a first drag,
    /// well away from it start nothing and move nothing, and each time the
    /// status line says how to start.
    #[test]
    fn a_first_click_or_drag_off_the_selection_says_how_to_start() {
        type Handler = fn(&Ui, &Response, &mut CanvasParts<'_>, &Viewport, &SchematicSymbolContext);
        let mut moving = DesignTestHost::default();
        moving
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        let editor = &mut moving.model.schematic.session.editor;
        editor.selection.select_only_component(1);
        moving.model.schematic.init_undo_history();
        arm_test_move(&mut moving, crate::state::MoveSelectionMode::Connected);
        let mut stretching =
            crate::schematic::view::stretch_interaction::tests::selected_stretch_wire();
        crate::workbench::app::arm_stretch_selection_in(
            &mut stretching.design.stretch_selection,
            &mut stretching.design.move_selection,
            &mut stretching.design.array_selection,
            stretching.design.schematic_visibility.wire_routing,
            &mut stretching.model,
            &mut stretching.workbench,
        );
        let cases: [(DesignTestHost, Handler); 2] = [
            (moving, handle_armed_move_selection),
            (
                stretching,
                crate::schematic::view::stretch_interaction::handle_armed_stretch_selection,
            ),
        ];

        let off = egui::pos2(450.0, 300.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: off,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let click = vec![
            vec![egui::Event::PointerMoved(off)],
            vec![button(true)],
            vec![button(false)],
        ];
        let drag = vec![
            vec![button(true)],
            vec![egui::Event::PointerMoved(off + egui::vec2(60.0, 40.0))],
            vec![egui::Event::PointerButton {
                pos: off + egui::vec2(60.0, 40.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        ];
        let geometry = |state: &DesignTestHost| {
            let document = state.model.schematic.document();
            (
                document
                    .components
                    .iter()
                    .map(|part| part.pos)
                    .collect::<Vec<_>>(),
                document
                    .wires
                    .iter()
                    .map(|wire| wire.points.clone())
                    .collect::<Vec<_>>(),
            )
        };
        for (mut state, handle) in cases {
            let drawn = geometry(&state);
            let symbols = schematic_symbol_context(&state);
            let ctx = egui::Context::default();
            for gesture in [&click, &drag] {
                state.workbench.prompt = None;
                for events in gesture.iter().cloned() {
                    let _ = ctx.run_headless(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(600.0, 400.0),
                            )),
                            events,
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                let bounds = ui.max_rect();
                                let response = ui.interact(
                                    bounds,
                                    egui::Id::new("transform-canvas"),
                                    // accessibility-pointer-shim: synthetic input for the transform handler test.
                                    egui::Sense::click_and_drag(),
                                );
                                let viewport = Viewport {
                                    offset: egui::Pos2::ZERO,
                                    zoom: 1.0,
                                    bounds,
                                };
                                handle(
                                    ui,
                                    &response,
                                    &mut canvas_parts(&mut state),
                                    &viewport,
                                    &symbols,
                                );
                            });
                        },
                    );
                }
                assert_eq!(state.prompt_text(), Some(START_FROM_THE_SELECTION));
                assert_eq!(geometry(&state), drawn);
            }
            assert!(state.design.move_selection.armed || state.design.stretch_selection.armed);
            assert_eq!(state.design.move_selection.canvas.anchor, None);
            assert_eq!(state.design.stretch_selection.canvas.gesture.anchor, None);
        }
    }
}
