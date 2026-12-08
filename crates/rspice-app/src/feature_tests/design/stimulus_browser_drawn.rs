//! The navigator's stimulus browser drawn through a whole application.

use super::stimulus_browser::library;
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::app::actions::stimulus as stimulus_verbs;
use rspice_app_design::workbench::state::stimulus_editor::PURPOSE_FIELD;
use rspice_app_state::state::ComponentType;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// The purpose is a field like any other: committed into the stimulus as
/// one step of the project's Undo.
#[test]
fn editing_the_purpose_is_one_undo_step() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    let purpose = |app: &RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .by_name("sensor_diff_1k")
            .expect("held")
            .purpose
            .clone()
    };
    let id = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("sensor_diff_1k")
        .expect("held")
        .id();
    stimulus_verbs::edit_field(
        id,
        &mut app.state.model,
        &mut app.state.workbench,
        PURPOSE_FIELD,
        "differential sensor drive",
    );
    assert_eq!(purpose(&app), "differential sensor drive");

    app.execute_command_key(ids::UNDO);
    assert_eq!(purpose(&app), "");
}

/// Place arms the cursor with the stimulus as the library holds it.
#[test]
fn place_arms_the_selected_stimulus() {
    use rspice_app_state::state::Tool;

    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    stimulus_verbs::place_selected_definition(
        app.state.design.selected_stimulus_definition.as_deref(),
        &mut app.state.model,
        &mut app.state.workbench,
    );

    assert_eq!(
        app.state.model.schematic.session.editor.tool,
        Tool::Place(ComponentType::VoltageSourceSin)
    );
    let armed = app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_stimulus
        .clone()
        .expect("a definition is armed");
    assert_eq!(armed.definition(), "sensor_diff_1k");
}
