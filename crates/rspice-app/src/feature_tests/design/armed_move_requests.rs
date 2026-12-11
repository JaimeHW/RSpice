//! An armed move answers its canvas request through the whole application: the
//! request rechecks the source, the mode and the draft it was armed under, and one refused for a replaced
//! draft never cancels the replacement.

use crate::workbench::app_state::AppState;
use rspice_app_design::schematic::view::move_interaction::*;
use rspice_app_design::schematic::view::requests::editor_request_source;
use rspice_app_design::schematic::view::schematic_symbol_context;
use rspice_app_design::workbench::app::dialogs::selection::move_selection::cancel_armed_move_selection_in;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::Point;
use rspice_app_state::state::Tool;
use rspice_schematic_editor::view::transform_input::TransformInputTransition;

fn arm_test_move(state: &mut AppState, mode: rspice_app_state::state::MoveSelectionMode) {
    state.design.move_selection.mode = mode;
    rspice_app_design::workbench::app::dialogs::selection::move_selection::arm_move_selection_in(
        &mut state.design.move_selection,
        &mut state.design.stretch_selection,
        &mut state.design.array_selection,
        &mut state.model,
    );
    assert!(state.design.move_selection.armed);
}

#[test]
fn move_requests_recheck_source_mode_and_draft_without_cancelling_a_replacement() {
    for change in [
        "none",
        "document",
        "selection",
        "mode",
        "draft",
        "modal",
        "read-only",
        "tool",
        "replacement",
    ] {
        let mut state = AppState::default();
        let id = state
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::origin());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);
        state.model.schematic.clear_undo_history();
        arm_test_move(
            &mut state,
            rspice_app_state::state::MoveSelectionMode::Connected,
        );
        let expected = state.design.move_selection.canvas.clone();
        let mut next = expected.clone();
        next.preview_delta = Point::new(100, 0);
        let request = capture(
            &state.canvas_parts(),
            TransformInputTransition {
                expected,
                next,
                commit: true,
                missed: false,
            },
        );
        match change {
            "document" => state.model.active_schematic_epoch += 1,
            "selection" => state.model.schematic.session.editor.selection.clear(),
            "mode" => {
                state.design.move_selection.mode = rspice_app_state::state::MoveSelectionMode::Shove
            }
            "draft" => state.design.move_selection.canvas.anchor = Some(Point::new(10, 0)),
            "modal" => state.settings.preferences_open = true,
            "read-only" => state.model.schematic.session.read_only = true,
            "tool" => state.model.schematic.arm_tool(Tool::Select),
            "replacement" => {
                cancel_armed_move_selection_in(&mut state.design.move_selection, &mut state.model);
                arm_test_move(
                    &mut state,
                    rspice_app_state::state::MoveSelectionMode::Connected,
                );
                assert_eq!(
                    request.transition.expected,
                    state.design.move_selection.canvas
                );
                assert_eq!(request.source, editor_request_source(&state));
                assert_ne!(request.generation, state.design.move_selection.generation);
            }
            "none" => {}
            _ => unreachable!(),
        }
        let canvas = state.design.move_selection.canvas.clone();
        let symbols = schematic_symbol_context(&state);
        apply(&mut state.canvas_parts(), &symbols, request);
        if change == "none" {
            assert_eq!(
                state.model.schematic.document().components[0].pos,
                Point::new(100, 0)
            );
            assert_eq!(
                state.model.schematic.undo_description(),
                Some("move selection")
            );
        } else {
            assert_eq!(
                state.model.schematic.document().components[0].pos,
                Point::origin(),
                "{change}"
            );
            assert!(!state.model.schematic.can_undo(), "{change}");
            assert_eq!(state.design.move_selection.canvas, canvas, "{change}");
            assert!(state.design.move_selection.armed, "{change}");
        }
    }
}

/// A Move armed on a selection that is then emptied stops at the next frame
/// with one warning notice that says why, and the tool lets go.
#[test]
fn a_move_whose_selection_went_stops_with_one_warning_notice() {
    use crate::workbench::RSpiceApp;
    use rspice_app_design::workbench::design::commands::DesignCommand;
    use rspice_app_state::workbench::workspace::Workspace;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    app.execute_command_key(DesignCommand::MoveSelection.key());
    assert!(app.state.design.move_selection.armed, "Move is armed");
    app.state.raised_notices();

    app.state.model.schematic.session.editor.selection.clear();
    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    user.settle();

    assert_eq!(
        user.app.state.raised_notices(),
        [(
            "Move cancelled".to_owned(),
            "The selection changed after Move started, so nothing was moved. Start Move again to \
             move the new selection."
                .to_owned()
        )]
    );
    assert!(!user.app.state.design.move_selection.armed);
    assert_ne!(
        user.app.state.model.schematic.session.editor.tool,
        Tool::MoveSelection
    );
}
