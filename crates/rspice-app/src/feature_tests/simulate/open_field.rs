//! What a command or another page does with the field being typed in, in
//! whole frames of the application. Whatever reads what the fields hold, or
//! takes the reader elsewhere, has the field let go first, on every page: what
//! was typed is in the plan, or it is refused, and then a run does not start
//! and a save names the field it left out.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::Key;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;
use rspice_app_workbench::workbench::framework::command_registry::ids;

use super::commit_rule::{analyses_page, field_and_focus, type_into};
use crate::feature_tests::replay::{PRIMARY, Replay};
use crate::workbench::RSpiceApp;
use crate::workbench::commands::vocabulary::ShellCommand;

/// A folder of the test's own, removed when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir("open-field"))
    }

    /// The session's project, saved in the folder.
    fn save(&self, app: &mut RSpiceApp) -> PathBuf {
        let file = self.0.join("bridge.rspiceproj");
        assert!(app.state.save_project_to_path(&file), "the project saves");
        file
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The fixture on its Monte Carlo page.
fn monte_carlo_page() -> Replay {
    let mut replay = analyses_page();
    replay.app.state.simulate.simulation_page = SimulationPage::MonteCarlo;
    replay.frames(Vec::new());
    replay
}

fn trials(app: &RSpiceApp) -> u32 {
    app.state.model.sim_setup.run_set.monte_carlo.trials
}

/// The trials the project file at `path` holds.
fn saved_trials(path: &Path) -> u32 {
    let text = std::fs::read_to_string(path).expect("the project file");
    let after = text
        .split("\"trials\"")
        .nth(1)
        .expect("the file holds the trials");
    after
        .trim_start_matches([':', ' '])
        .split(|character: char| !character.is_ascii_digit())
        .next()
        .and_then(|digits| digits.parse().ok())
        .expect("a number of trials")
}

/// Press Ctrl+S and wait for the save to end.
fn save(replay: &mut Replay) {
    replay.key(Key::S, PRIMARY);
    let started = Instant::now();
    while replay.app.state.shell.project_save.is_some() {
        assert!(started.elapsed() < Duration::from_secs(60), "no save ended");
        std::thread::sleep(Duration::from_millis(5));
        replay.frame(Vec::new());
    }
}

/// Press the navigator's row for the page called `page`.
fn open_page(replay: &mut Replay, page: &str) {
    let shown = replay.frames(Vec::new());
    let row = shown
        .iter()
        .filter(|control| control.label == page)
        .min_by(|a, b| a.center.x.total_cmp(&b.center.x))
        .unwrap_or_else(|| panic!("the navigator lists {page}"));
    replay.press_at(row.center);
}

/// A save holds the value still being typed, and the caret stays where it
/// was. Another page, another workspace and an exit take it too.
#[test]
fn the_value_being_typed_is_taken_before_anything_else_goes_on() {
    let folder = Folder::new();
    let mut replay = monte_carlo_page();
    let file = folder.save(&mut replay.app);

    type_into(&mut replay, "Trials", "37");
    save(&mut replay);
    assert_eq!((trials(&replay.app), saved_trials(&file)), (37, 37));
    let (_, focus) = field_and_focus(&mut replay, "Trials");
    assert_eq!(focus.as_deref(), Some("Trials"), "the caret stays");

    type_into(&mut replay, "Trials", "41");
    open_page(&mut replay, "Outputs");
    assert_eq!(
        replay.app.state.simulate.simulation_page,
        SimulationPage::Outputs
    );
    assert_eq!(trials(&replay.app), 41);

    open_page(&mut replay, "Monte Carlo");
    type_into(&mut replay, "Trials", "43");
    replay.app.execute_command_key(ids::DESIGN_WORKSPACE);
    replay.frames(Vec::new());
    assert_eq!(replay.app.state.workbench.workspace, Workspace::Design);
    assert_eq!(trials(&replay.app), 43);

    replay.app.execute_command_key(ids::SIMULATE_WORKSPACE);
    replay.frames(Vec::new());
    type_into(&mut replay, "Trials", "47");
    replay.app.execute_command_key(ShellCommand::Exit.key());
    replay.frames(Vec::new());
    assert_eq!(trials(&replay.app), 47);
    assert_eq!(
        replay
            .app
            .state
            .workbench
            .confirmation_dialog
            .pending_action,
        Some(ConfirmationAction::Exit),
        "the value is unsaved work"
    );
}
