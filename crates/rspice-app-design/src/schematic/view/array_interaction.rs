//! Bind array canvas requests to the app-owned checked transaction.

use super::{
    SchematicSymbolContext, parts::CanvasParts, requests::editor_request_source, viewport::Viewport,
};
use crate::state::{SchematicArrayPlacement, Tool};
use crate::workbench::app::schematic::stale_arm::CREATE_ARRAY;
use crate::workbench::app::{
    ArraySelectionDialogState, armed_array_selection_authority, armed_array_selection_plan,
    cancel_armed_array_selection_in, return_to_array_form,
};
use egui::{Response, Ui};
use rspice_schematic_editor::view::array_interaction::{self, ArrayInputRequest, ArrayInputView};
use rspice_schematic_editor::view::transform_input::TransformInputTransition;

pub(super) fn handle_armed_array_selection(
    ui: &Ui,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    grid_size: i32,
    symbol_context: &SchematicSymbolContext,
) {
    if state.application_modal_open()
        || state.model.schematic.session.editor.tool != Tool::ArraySelection
        || !state.design.array_selection.armed
    {
        return;
    }
    // An array armed on a drawing that has changed since stops, and a
    // notice says why.
    if let Err(refusal) =
        armed_array_selection_authority(&state.design.array_selection, state.model)
    {
        let authority = state.design.array_selection.authority.as_ref();
        let notice = CREATE_ARRAY.stopped(authority, state.model, refusal);
        state.model.report_warning("Create array cancelled", notice);
        cancel_armed_array_selection_in(&mut state.design.array_selection, state.model);
        return;
    }
    // A pitch typed in the form places the array now; the pointer has no
    // pitch to give it.
    if state.design.array_selection.place_typed {
        state.design.array_selection.place_typed = false;
        commit_armed_array_selection(state, symbol_context);
        return;
    }
    if let Some(transition) = array_interaction::input(
        ui,
        response,
        viewport,
        ArrayInputView {
            canvas: &state.design.array_selection.canvas,
            kind: state.design.array_selection.kind,
            grid_size,
            snap_engine: &state.model.schematic.session.editor.snap_engine,
        },
    ) {
        let request = capture(state, transition);
        apply(state, symbol_context, request);
    }
}

pub fn capture(state: &CanvasParts<'_>, transition: TransformInputTransition) -> ArrayInputRequest {
    let draft = &state.design.array_selection;
    ArrayInputRequest {
        source: editor_request_source(state),
        selection: state.model.schematic.session.editor.selection.clone(),
        generation: draft.generation,
        kind: draft.kind,
        count: draft.count.clone(),
        naming: draft.naming.clone(),
        transition,
    }
}

pub fn apply(
    state: &mut CanvasParts<'_>,
    symbols: &SchematicSymbolContext,
    request: ArrayInputRequest,
) {
    let draft = &state.design.array_selection;
    if request.source != editor_request_source(state)
        || request.selection != state.model.schematic.session.editor.selection
        || request.generation != draft.generation
        || request.kind != draft.kind
        || request.count != draft.count
        || request.naming != draft.naming
        || request.transition.expected != draft.canvas
        || state.model.schematic.session.editor.tool != Tool::ArraySelection
        || !draft.armed
        || state.application_modal_open()
        || armed_array_selection_authority(&state.design.array_selection, state.model).is_err()
    {
        return;
    }
    state.design.array_selection.canvas = request.transition.next;
    if request.transition.commit {
        commit_armed_array_selection(state, symbols);
    }
}

pub(super) fn array_placement(
    draft: &ArraySelectionDialogState,
) -> Result<SchematicArrayPlacement, &'static str> {
    array_interaction::array_placement(draft.kind, &draft.canvas)
}

fn commit_armed_array_selection(
    state: &mut CanvasParts<'_>,
    symbol_context: &SchematicSymbolContext,
) {
    if let Err(refusal) =
        armed_array_selection_authority(&state.design.array_selection, state.model)
    {
        let authority = state.design.array_selection.authority.as_ref();
        let notice = CREATE_ARRAY.stopped(authority, state.model, refusal);
        state.model.report_warning("Create array cancelled", notice);
        cancel_armed_array_selection_in(&mut state.design.array_selection, state.model);
        return;
    }
    let plan = match array_placement(&state.design.array_selection)
        .map_err(str::to_owned)
        .and_then(|placement| {
            armed_array_selection_plan(&state.design.array_selection, state.model, placement)
        }) {
        Ok(plan) => plan,
        Err(message) => {
            refuse_array(state, format!("Array not created: {message}"));
            return;
        }
    };

    let sheets = &state.model.workspace.content.design_management;
    let catalog = sheets.sheet_catalog(
        &state
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key(),
    );
    let on_sheet =
        |id| rspice_schematic_editor::view::design_view::object_is_on_active_sheet(catalog, id);
    match state.model.schematic.array_selection_resolved(
        &plan,
        &on_sheet,
        |component| symbol_context.named_terminal_points(component),
        |component| symbol_context.component_bounds_tuple(component),
    ) {
        Ok(impact) => {
            state.sync_active_schematic_to_workspace();
            let copies = impact.replicas;
            state.prompt(format!(
                "Added {copies} {} ({} members).",
                if copies == 1 { "copy" } else { "copies" },
                copies.saturating_add(1)
            ));
            cancel_armed_array_selection_in(&mut state.design.array_selection, state.model);
        }
        Err(error) => {
            let reason = error.describe(state.model.schematic.document());
            refuse_array(state, format!("Array not created: {reason}"));
        }
    }
}

/// A placement the drawing refused goes back to the form, filled in as it
/// was and stating why, so the count or the pitch can change.
fn refuse_array(state: &mut CanvasParts<'_>, message: String) {
    state.prompt(message.clone());
    return_to_array_form(
        &mut state.design.array_selection,
        state.model,
        Some(message),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::view::schematic_symbol_context;
    use crate::state::{Component, ComponentType, Point};
    use crate::workbench::design::test_host::{DesignTestHost, canvas_parts};
    use rspice_ui_kit::raster::HeadlessContext as _;

    #[test]
    fn armed_array_commit_creates_one_transaction_and_returns_to_select() {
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
        state.model.schematic.recalculate_runtime_state();
        state.model.schematic.clear_undo_history();
        crate::workbench::app::open_array_selection_dialog_in(
            &mut state.design.array_selection,
            &mut state.design.move_selection,
            &mut state.design.stretch_selection,
            &mut state.model,
        );
        state.design.array_selection.arm();
        state.design.array_selection.canvas.preview_delta = Point::new(100, 0);
        state.model.schematic.arm_tool(Tool::ArraySelection);
        let symbols = schematic_symbol_context(&state);

        let ctx = egui::Context::default();
        state.design.array_selection.canvas.preview_delta.x -=
            state.model.schematic.document().grid_size;
        for commit in [false, true] {
            let events = if commit {
                [egui::Key::ArrowRight, egui::Key::Enter]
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
                            egui::Id::new("array-canvas"),
                            // accessibility-pointer-shim: synthetic input for the array handler test.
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
                        let grid_size = state.model.schematic.document().grid_size;
                        handle_armed_array_selection(
                            ui,
                            &response,
                            &mut canvas_parts(&mut state),
                            &viewport,
                            grid_size,
                            &symbols,
                        );
                    });
                },
            );
        }

        assert_eq!(state.model.schematic.document().components.len(), 8);
        assert_eq!(
            state.model.schematic.undo_description(),
            Some("create array")
        );
        assert_eq!(state.model.schematic.session.editor.tool, Tool::Select);
        assert!(!state.design.array_selection.armed);
        assert!(state.model.schematic.undo());
        assert_eq!(state.model.schematic.document().components.len(), 1);
        assert!(!state.model.schematic.can_undo());
    }

    /// Arm Create array on the selected parts and wires with `pitch`, and
    /// commit it.
    fn commit_array_of(
        state: &mut DesignTestHost,
        components: &[u64],
        wires: &[u64],
        pitch: Point,
    ) {
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.clear();
        for id in components {
            selection.select_component(*id);
        }
        for id in wires {
            selection.select_wire(*id);
        }
        state.model.schematic.recalculate_runtime_state();
        state.model.schematic.clear_undo_history();
        crate::workbench::app::open_array_selection_dialog_in(
            &mut state.design.array_selection,
            &mut state.design.move_selection,
            &mut state.design.stretch_selection,
            &mut state.model,
        );
        state.design.array_selection.arm();
        state.design.array_selection.canvas.preview_delta = pitch;
        state.model.schematic.arm_tool(Tool::ArraySelection);
        let symbols = schematic_symbol_context(state);
        commit_armed_array_selection(&mut canvas_parts(state), &symbols);
    }

    #[test]
    fn another_sheets_wire_does_not_block_the_array() {
        use crate::state::Wire;
        // R1 on the active sheet; on Sheet 2, a wire right where the
        // first replica will stand.
        let mut state = crate::schematic::view::sheet_visibility::two_sheet_host(&[1], &[2]);
        let drawing = state.model.schematic.document_mut_for_test();
        drawing
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        drawing.wires.push(Wire::segment(
            2,
            Point::new(-200, 100),
            Point::new(400, 100),
        ));

        commit_array_of(&mut state, &[1], &[], Point::new(0, 100));

        assert_eq!(
            state.design.array_selection.canvas.preview_error, None,
            "a wire the active sheet does not show refused the array"
        );
        assert_eq!(state.model.schematic.document().components.len(), 8);
    }

    #[test]
    fn the_array_takes_no_wire_or_junction_from_another_sheet() {
        use crate::state::{Junction, Wire};
        // R3 and R4 stand unconnected on the active sheet, under a selected
        // wire. Sheet 2 reuses the layout: a wire joins its two parts at the
        // same points, and a junction sits on the selected wire's line.
        let mut state =
            crate::schematic::view::sheet_visibility::two_sheet_host(&[1, 3, 5], &[2, 6]);
        let r3 = Component::new(1, ComponentType::Resistor, Point::origin());
        let r4 = Component::new(3, ComponentType::Resistor, Point::new(100, 0));
        let r3_right = r3.terminal_positions()[1].1;
        let r4_left = r4.terminal_positions()[0].1;
        let drawing = state.model.schematic.document_mut_for_test();
        drawing.components.extend([r3, r4]);
        drawing.wires.push(Wire::segment(2, r3_right, r4_left));
        drawing
            .wires
            .push(Wire::segment(5, Point::new(-50, -50), Point::new(150, -50)));
        drawing
            .junctions
            .push(Junction::new(6, Point::new(50, -50)));

        commit_array_of(&mut state, &[1, 3], &[5], Point::new(0, 200));

        assert_eq!(state.design.array_selection.canvas.preview_error, None);
        let document = state.model.schematic.document();
        assert_eq!(document.components.len(), 16);
        assert!(
            document
                .wires
                .iter()
                .filter(|wire| wire.id != 2 && wire.id != 5)
                .all(|wire| wire.points.iter().all(|point| point.y % 200 == 150)),
            "only the selected wire is replicated: {:?}",
            document.wires
        );
        assert_eq!(
            document.junctions.len(),
            1,
            "Sheet 2's junction was replicated onto the array"
        );
    }

    /// A placement the drawing refuses leaves the drawing as it was and
    /// returns to the form, filled in as it was and saying why.
    #[test]
    fn a_rejected_array_returns_to_its_form_without_mutating_the_document() {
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
        state.model.schematic.recalculate_runtime_state();
        state.model.schematic.clear_undo_history();
        crate::workbench::app::open_array_selection_dialog_in(
            &mut state.design.array_selection,
            &mut state.design.move_selection,
            &mut state.design.stretch_selection,
            &mut state.model,
        );
        state.design.array_selection.arm();
        state.design.array_selection.canvas.preview_delta = Point::new(1, 0);
        state.model.schematic.arm_tool(Tool::ArraySelection);
        let symbols = schematic_symbol_context(&state);

        commit_armed_array_selection(&mut canvas_parts(&mut state), &symbols);

        assert_eq!(state.model.schematic.document().components.len(), 1);
        let draft = &state.design.array_selection;
        assert!(!draft.armed && draft.open, "the form is back");
        assert_eq!(draft.count, "8 \u{00d7} 1");
        assert!(
            draft
                .refusal
                .as_deref()
                .is_some_and(|refusal| refusal.starts_with("Array not created:")),
            "{:?}",
            draft.refusal
        );
        assert_ne!(
            state.model.schematic.session.editor.tool,
            Tool::ArraySelection
        );
        assert!(!state.model.schematic.can_undo());
    }

    /// A replica whose wire end or pin would land inside a wire already on
    /// the sheet is refused, so Create array can never leave the undotted,
    /// unsplit T a paste used to (audit W-9). R1 is arrayed downwards, once
    /// with a stub wire off its right pin and once bare; a rail runs through
    /// the first copy's stub end, then through its pin.
    #[test]
    fn an_array_copy_touching_a_wire_is_refused_rather_than_left_as_a_bare_t() {
        use crate::state::Wire;
        let part = Component::new(1, ComponentType::Resistor, Point::origin());
        let pin = part.terminal_positions()[1].1;
        let stub_end = Point::new(pin.x + 20, pin.y);
        for (case, stub, touch) in [("stub end", true, stub_end), ("pin", false, pin)] {
            let mut state = DesignTestHost::default();
            let drawing = state.model.schematic.document_mut_for_test();
            drawing.components.push(part.clone());
            if stub {
                drawing.wires.push(Wire::segment(2, pin, stub_end));
            }
            drawing.wires.push(Wire::segment(
                3,
                Point::new(touch.x, touch.y + 50),
                Point::new(touch.x, touch.y + 150),
            ));
            let wire_points = |state: &DesignTestHost| -> Vec<Vec<Point>> {
                let document = state.model.schematic.document();
                document
                    .wires
                    .iter()
                    .map(|wire| wire.points.clone())
                    .collect()
            };
            let before = wire_points(&state);

            let wires: &[u64] = if stub { &[2] } else { &[] };
            commit_array_of(&mut state, &[1], wires, Point::new(0, 100));

            let refusal = state
                .design
                .array_selection
                .refusal
                .clone()
                .unwrap_or_default();
            assert!(
                refusal.contains("A copy would touch a wire."),
                "{case}: {refusal:?}"
            );
            let document = state.model.schematic.document();
            assert_eq!(document.components.len(), 1, "{case}");
            assert!(document.junctions.is_empty(), "{case}");
            assert_eq!(wire_points(&state), before, "{case}");
            assert!(!state.model.schematic.can_undo(), "{case}");
        }
    }
}
