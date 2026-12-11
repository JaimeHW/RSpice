//! Commands over device models where the shell decides the outcome: its
//! prologue holding a command back while no project is open, the command
//! registry a command is reachable through, and the project history that
//! undoes what one saved. The models feature's own answers are its own
//! tests'.

use crate::workbench::RSpiceApp;
use crate::workbench::commands::vocabulary::command_registry;
use rspice_app_models::workbench::models::commands::ModelsCommand;
use rspice_app_models::workbench::surfaces::workspace::open_new_card;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::{
    CommandAvailability, CommandFlags, ids,
};

/// Every model command is reachable through the registry under its key,
/// and those that write the project or its model files wait for a project
/// operation in flight.
#[test]
fn every_model_command_is_reachable_through_the_registry() {
    for command in ModelsCommand::ALL {
        let key = command.key();
        assert_eq!(command_registry().resolve(key.as_str()), Some(key));
        assert!(
            command_registry().order().contains(&key),
            "{key:?} must be reachable through the command registry"
        );
        assert_eq!(command.declared_spec().group, "Models");
    }
    for command in [
        ModelsCommand::AddModelFile,
        ModelsCommand::ModelNew,
        ModelsCommand::ModelCreateProjectCopy,
        ModelsCommand::ModelSaveRevision,
    ] {
        assert!(
            command
                .declared_spec()
                .flags
                .contains(CommandFlags::BLOCKED_BY_PROJECT_OPERATION),
            "{command:?} writes the project"
        );
    }
}

/// Save model writes the model being edited into the project's own models
/// as one step of the project's history: Undo takes it back, and the model
/// stays open with its changes to save again.
#[test]
fn save_model_saves_into_the_project_and_undo_takes_it_back() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    let save = ModelsCommand::ModelSaveRevision.key();
    assert_eq!(
        app.command_availability(save),
        CommandAvailability::Disabled("no model is being edited")
    );

    open_new_card(&mut app.state.models.workspace, "dcmd", "D");
    let before = app.state.model.workspace.content.project.revision();
    assert_eq!(
        app.command_availability(save),
        CommandAvailability::Available
    );
    app.execute_command_key(save);

    assert!(
        app.state.model.workspace.content.project.revision() > before,
        "the save advances the project's revision"
    );
    assert!(
        app.state
            .model
            .model_library_manager
            .get_library("dcmd project")
            .is_some(),
        "the model is one of the project's own"
    );
    assert_eq!(
        app.command_availability(save),
        CommandAvailability::Disabled("the model being edited has no changes to save")
    );

    app.state
        .undo_project_design()
        .expect("Undo succeeds")
        .expect("the save is one step of the project's history");
    assert!(
        app.state
            .model
            .model_library_manager
            .get_library("dcmd project")
            .is_none(),
        "Undo took the save back"
    );
}

/// Ctrl+Z that takes away the library the selected model is in leaves no
/// model selected by the end of the frame the key arrived in: the step
/// raises the request, and the models feature answers it as Undo returns.
#[test]
fn undoing_the_selected_models_save_clears_the_selection_in_its_frame() {
    use crate::feature_tests::replay::{PRIMARY, Replay};

    let mut replay = Replay::new();
    let app = &mut replay.app;
    app.state.model.model_library_manager.clear();
    open_new_card(&mut app.state.models.workspace, "dsel", "D");
    app.execute_command_key(ModelsCommand::ModelSaveRevision.key());
    app.state
        .model
        .model_library_manager
        .select_library("dsel project")
        .expect("the saved model's library is loaded");
    app.state.models.selected_model = Some("dsel".to_owned());
    app.state.workbench.activate(Workspace::Design);

    let z = |pressed| egui::Event::Key {
        key: egui::Key::Z,
        physical_key: Some(egui::Key::Z),
        pressed,
        repeat: false,
        modifiers: PRIMARY,
    };
    replay.frame(vec![z(true), z(false)]);

    assert!(
        replay
            .app
            .state
            .model
            .model_library_manager
            .get_library("dsel project")
            .is_none(),
        "Ctrl+Z took the save back"
    );
    assert_eq!(
        replay.app.state.models.selected_model, None,
        "no model is left selected in a library that is gone"
    );
}

/// Editing waits for a part in hand, and Save for an open project, even
/// with a model left open.
#[test]
fn model_commands_wait_for_a_part_in_hand_and_an_open_project() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    assert_eq!(
        app.command_availability(ModelsCommand::ModelEditor.key()),
        CommandAvailability::Disabled("no part is chosen in the Models workspace")
    );
    assert_eq!(
        app.command_availability(ModelsCommand::ModelCreateProjectCopy.key()),
        CommandAvailability::Disabled("no part is chosen in the Models workspace")
    );

    open_new_card(&mut app.state.models.workspace, "dclosed", "D");
    app.state.close_project_session();
    assert_eq!(
        app.command_availability(ModelsCommand::ModelSaveRevision.key()),
        CommandAvailability::Disabled("no project is open")
    );
}

/// The Models workspace is opened by the key other features name it by,
/// behind the prologue every command shares: with no project open it is
/// refused and the workspace stays where it was; with one, it opens.
#[test]
fn model_commands_raised_by_key_run_behind_the_shared_prologue() {
    let mut app = RSpiceApp::test_instance();
    app.state.close_project_session();
    let workspace = app.state.workbench.workspace;
    assert_ne!(workspace, Workspace::Models);
    assert_eq!(
        app.command_availability(ids::MODELS_CATALOG),
        CommandAvailability::Disabled("no project is open")
    );
    app.execute_command_key(ids::MODELS_CATALOG);
    assert_eq!(app.state.workbench.workspace, workspace);

    app.state.open_project_session();
    app.execute_command_key(ids::MODELS_CATALOG);
    assert_eq!(app.state.workbench.workspace, Workspace::Models);
}
