//! Full screen leaves out the window's chrome and nothing else: a run
//! starts, and the start screen and the Examples open and close, as they do
//! in the window.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use rspice_app_project::workbench::project::commands::ProjectCommand;

use super::commit_rule::{analyses_page, anything_ran, run_to_its_end};
use crate::feature_tests::replay::Replay;
use crate::workbench::commands::vocabulary::ShellCommand;

fn in_full_screen() -> Replay {
    let mut replay = analyses_page();
    replay.app.state.workbench.full_screen_presentation = true;
    replay.frames(Vec::new());
    replay
}

/// Whether a dialog named `title` is drawn.
fn dialog_drawn(replay: &mut Replay, title: &str) -> bool {
    replay
        .frames(Vec::new())
        .iter()
        .any(|control| control.role == Role::Dialog && control.label == title)
}

#[test]
fn run_starts_in_full_screen() {
    let mut replay = in_full_screen();

    replay.key(Key::F5, Modifiers::NONE);

    assert!(anything_ran(&replay.app), "the run waits for the window");
    run_to_its_end(&mut replay);
    assert!(replay.app.state.workbench.full_screen_presentation);
}

#[test]
fn the_start_screen_and_the_examples_open_and_close_in_full_screen() {
    for (command, title) in [
        (ShellCommand::Examples.key(), "Examples"),
        (ProjectCommand::ProjectLauncher.key(), "Projects"),
    ] {
        let mut replay = in_full_screen();

        replay.app.execute_command_key(command);
        assert!(dialog_drawn(&mut replay, title), "{title} is not drawn");
        replay.key(Key::Escape, Modifiers::NONE);

        assert!(!dialog_drawn(&mut replay, title), "{title} stays open");
        assert!(replay.app.state.workbench.full_screen_presentation);
        assert!(replay.app.state.project.examples_selection.is_none());
        assert!(!replay.app.state.project.project_launcher_open);
    }
}
