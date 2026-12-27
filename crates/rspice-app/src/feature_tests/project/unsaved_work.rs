//! What the window says of unsaved work, through whole application frames:
//! the title it carries, after New project, edits, saves and Close project.

use crate::workbench::app::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// File → New project "Bandgap", created where the dialog offers, with the
/// Design workspace on its top schematic.
fn bandgap() -> User {
    let mut user = User::new(RSpiceApp::test_instance());
    user.app.execute_command_key(ids::NEW_PROJECT);
    user.settle();
    user.app.state.project.new_project.name = "Bandgap".to_owned();
    user.settle();
    user.click("Create");
    assert!(
        !user.app.state.project.new_project.open,
        "the project is created"
    );
    user
}

/// A cell named `name` made with New cell, which the Design workspace then
/// shows.
fn new_cell(user: &mut User, name: &str) {
    user.app.execute_command_key(ProjectCommand::NewCell.key());
    user.settle();
    name.clone_into(&mut user.app.state.project.new_cell_name);
    user.settle();
    user.click("Create");
}

/// The window's title names the document in front and marks unsaved work
/// after the project's name, where the title the window paints marks it,
/// whichever document holds it. Save writes every document of the project, so
/// the mark goes and the status line names the project. With no project open
/// the title is the application's name.
#[test]
fn the_window_title_marks_the_project_unsaved_until_a_save_writes_all_of_it() {
    let mut user = bandgap();
    assert_eq!(
        user.app.last_window_title,
        "top \u{2014} Bandgap \u{2014} RSpice"
    );

    user.place(ComponentType::Resistor, Point::new(0, 0));
    new_cell(&mut user, "second");
    user.place(ComponentType::Capacitor, Point::new(0, 0));
    user.settle();
    assert_eq!(
        user.app.last_window_title, "second \u{2014} Bandgap* \u{2014} RSpice",
        "top and second are unsaved"
    );

    user.app.execute_command_key(ids::SAVE);
    user.settle();
    assert_eq!(user.app.state.prompt_text(), Some("Saved Bandgap"));
    assert_eq!(
        user.app.last_window_title, "second \u{2014} Bandgap \u{2014} RSpice",
        "both are saved"
    );

    user.app
        .execute_command_key(ProjectCommand::CloseProject.key());
    user.settle();
    assert!(!user.app.state.platform.project_lifecycle.is_open());
    assert_eq!(user.app.last_window_title, "RSpice");
}
