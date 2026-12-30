//! What a command or another page does with the field being typed in, in
//! whole frames of the application. Whatever reads what the fields hold, or
//! takes the reader elsewhere, has the field let go first, on every page: what
//! was typed is in the plan, or it is refused, and then a run does not start
//! and a save names the field it left out.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui::{Key, Modifiers, vec2};
use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::state::{ComponentType, Point, SimulationPage, VerificationPage};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::{
    ConfirmationAction, ConfirmationResponse,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::state::Drawer;

use super::commit_rule::{analyses_page, anything_ran, field_and_focus, type_into};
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
    while replay.app.state.save_is_running() {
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

/// What the status line says.
fn said(app: &RSpiceApp) -> String {
    app.state.prompt_text().unwrap_or_default().to_owned()
}

/// Take away what the last gesture was answered with.
fn forget_said(app: &mut RSpiceApp) {
    app.state.workbench.prompt = None;
    app.state.workbench.toasts = Default::default();
}

/// A save holds the value still being typed, and the caret stays where it
/// was. Another page, another workspace, an exit and the computer shutting
/// down take it too.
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
    folder.save(&mut replay.app);
    replay.frames(Vec::new());
    type_into(&mut replay, "Trials", "45");
    assert!(
        replay.app.keep_for_session_end().is_some(),
        "the system waits"
    );
    replay.frames(Vec::new());
    assert_eq!(trials(&replay.app), 45);
    let kept = &replay.app.state.platform.project_autosave;
    assert_eq!(kept.written().len(), 1, "the value is in an autosave");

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

/// Text that does not read holds a run back from any page, and each time the
/// status line names it and the page it stands on. A save saves everything
/// else and names it, and an exit asks first.
#[test]
fn a_refused_value_is_named_by_every_run_and_save_until_it_is_put_right() {
    let folder = Folder::new();
    let mut replay = monte_carlo_page();
    let file = folder.save(&mut replay.app);
    type_into(&mut replay, "Trials", "many");
    replay.key(Key::Tab, Modifiers::NONE);
    open_page(&mut replay, "Analyses");
    assert_eq!(
        replay.app.state.simulate.simulation_page,
        SimulationPage::Analyses
    );
    let named = |app: &RSpiceApp| {
        let said = said(app);
        assert_eq!(
            said,
            "Trials must be a whole number of 1 or more. \
             Correct it on the Monte Carlo page of Simulate."
        );
    };
    for _ in 0..2 {
        forget_said(&mut replay.app);
        replay.key(Key::F5, Modifiers::NONE);
        assert!(!anything_ran(&replay.app), "nothing starts");
        named(&replay.app);
    }

    forget_said(&mut replay.app);
    replay.app.state.model.sim_setup.run_set.monte_carlo.trials = 53;
    replay
        .app
        .state
        .model
        .workspace
        .content
        .project_metadata_dirty = true;
    save(&mut replay);
    assert_eq!(saved_trials(&file), 53, "everything else is saved");
    let said_after = said(&replay.app);
    assert!(
        said_after.contains("Saved ") && said_after.contains("Trials must be a whole number"),
        "{said_after}"
    );

    replay.app.execute_command_key(ShellCommand::Exit.key());
    replay.frames(Vec::new());
    assert!(replay.app.state.workbench.confirmation_dialog.visible);
    assert!(!replay.app.state.shell.exit_requested);
    replay.app.state.workbench.confirmation_dialog.close();

    open_page(&mut replay, "Monte Carlo");
    type_into(&mut replay, "Trials", "59");
    save(&mut replay);
    assert_eq!(saved_trials(&file), 59);
    assert!(!said(&replay.app).contains("Correct it"));
}

/// Leaving a project loses the text a field refused, so each way out asks
/// first and names the field. The same project opened again, whose tests have
/// the same identities, does not show the text.
#[test]
fn leaving_a_project_asks_about_a_refused_value_and_the_next_one_does_not_show_it() {
    let folder = Folder::new();
    let mut replay = monte_carlo_page();
    let file = folder.save(&mut replay.app);
    let recent = RecentFile {
        path: file,
        kind: RecentKind::Project,
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
        project_name: String::new(),
    };
    type_into(&mut replay, "Trials", "many");
    replay.key(Key::Tab, Modifiers::NONE);
    replay.frames(Vec::new());
    let asked = |app: &mut RSpiceApp, way: &str| {
        let dialog = &mut app.state.workbench.confirmation_dialog;
        assert!(dialog.visible, "{way} asks first");
        let hint = dialog.review_hint.clone().unwrap_or_default();
        assert!(
            hint.contains("Trials must be a whole number"),
            "{way}: {hint}"
        );
        dialog.close();
    };
    for way in ["new-project", "open-project", "close-project"] {
        replay.app.execute_command_key(CommandKey::new(way));
        replay.frames(Vec::new());
        asked(&mut replay.app, way);
    }
    replay.app.open_recent_file(recent.clone());
    asked(&mut replay.app, "a recent project");

    // Saving does not save the text, so the same question comes back.
    replay.app.open_recent_file(recent.clone());
    replay
        .app
        .handle_confirmation_response(ConfirmationResponse::Yes);
    let dialog = &replay.app.state.workbench.confirmation_dialog;
    assert!(dialog.visible && dialog.review_hint.is_some());
    assert_eq!(dialog.pending_path.as_ref(), Some(&recent.path));
    replay
        .app
        .handle_confirmation_response(ConfirmationResponse::No);
    replay.app.state.simulate.simulation_page = SimulationPage::MonteCarlo;
    replay.app.state.workbench.activate(Workspace::Simulate);
    replay.frames(Vec::new());
    let (field, _) = field_and_focus(&mut replay, "Trials");
    assert_eq!(field.value, trials(&replay.app).to_string());
    assert!(!said(&replay.app).contains("Trials must be"));
}

/// Each threshold of the safe operating area is the plan's as its field is
/// left, and Ctrl+S takes the one being typed in.
#[test]
fn a_safe_operating_area_threshold_is_taken_as_it_is_left() {
    let folder = Folder::new();
    let mut replay = analyses_page();
    folder.save(&mut replay.app);
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Verify);
    state.simulate.verification_page = VerificationPage::Checks;
    replay.frames(Vec::new());
    replay.click("SOA limits", Role::Button);
    replay.click("Check each transient", Role::CheckBox);
    let thresholds = |app: &RSpiceApp| {
        let limits = app
            .state
            .model
            .sim_setup
            .soa_checks
            .clone()
            .expect("limits");
        (limits.warning_percent, limits.critical_percent)
    };
    let critical = thresholds(&replay.app).1;
    type_into(&mut replay, "Warning at", "61");
    replay.click("Critical at", Role::TextInput);
    assert_eq!(thresholds(&replay.app), ("61".to_owned(), critical));
    type_into(&mut replay, "Critical at", "115");
    save(&mut replay);
    assert_eq!(thresholds(&replay.app), ("61".to_owned(), "115".to_owned()));
}

/// A list open from a cell closes on Escape, with what was ticked in it kept.
#[test]
fn escape_closes_the_list_of_an_outputs_analyses() {
    use rspice_app_state::state::{SavedOutput, SavedOutputCompatibility};

    let mut replay = analyses_page();
    let model = &mut replay.app.state.model;
    let plan = model.sim_setup.stable_analysis_plan().expect("a test").id();
    let output = SavedOutput::new(
        "vout",
        "V(out)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a valid output");
    model
        .workspace
        .content
        .add_saved_output(plan, output)
        .expect("the test takes it");
    replay.app.state.simulate.simulation_page = SimulationPage::Outputs;
    replay.frames(Vec::new());
    let ticks = |replay: &mut Replay| {
        let shown = replay.frames(Vec::new());
        shown
            .into_iter()
            .filter(|control| control.role == Role::MenuItemCheckBox)
            .collect::<Vec<_>>()
    };
    let cell = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.label.contains("Edit Analyses"))
        .expect("the row's Analyses cell");
    replay.press_at(cell.center);
    let listed = ticks(&mut replay);
    let analysis = listed.last().expect("the list is open").clone();
    replay.press_at(analysis.center);
    assert!(!ticks(&mut replay).is_empty(), "a tick keeps the list open");
    replay.key(Key::Escape, Modifiers::NONE);
    assert!(ticks(&mut replay).is_empty(), "Escape closes it");
    let payload = replay.app.state.model.workspace.content.plan_data(plan);
    assert!(matches!(
        payload.expect("the test's data").saved_outputs[0].compatible_analyses,
        SavedOutputCompatibility::Chosen { .. }
    ));
}

/// Escape in a drawer gives up what is typed in a field first, and closes the
/// drawer at the next press, or at the first where nothing is being typed.
/// Full screen gives way in the same order, once the drawing has let go of
/// its selection.
#[test]
fn escape_gives_up_the_field_before_the_drawer_or_full_screen() {
    let mut replay = Replay::of(RSpiceApp::test_instance()).sized(vec2(1000.0, 900.0));
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Design);
    let schematic = &mut state.model.schematic;
    let resistor = schematic.add_component(ComponentType::Resistor, Point::new(0, 0));
    schematic
        .session
        .editor
        .selection
        .select_only_component(resistor);
    let value = |app: &RSpiceApp| {
        app.state.model.schematic.document().components[0]
            .value
            .clone()
    };
    let before = value(&replay.app);
    let escape = |replay: &mut Replay| {
        replay.key(Key::Escape, Modifiers::NONE);
    };

    replay.app.state.workbench.toggle_drawer(Drawer::Inspector);
    replay.frames(Vec::new());
    let open = |replay: &Replay| replay.app.state.workbench.drawer.is_some();
    assert!(open(&replay), "the inspector is a drawer at this width");
    type_into(&mut replay, "Resistance, \u{3a9}", "47");
    escape(&mut replay);
    assert!(open(&replay), "the field has the first Escape");
    assert!(replay.app.state.commit_pending_inspector_edit());
    assert_eq!(value(&replay.app), before, "what was typed is given up");
    escape(&mut replay);
    assert!(!open(&replay), "the next one closes the drawer");
    replay.app.state.workbench.toggle_drawer(Drawer::Inspector);
    replay.frames(Vec::new());
    escape(&mut replay);
    assert!(
        !open(&replay),
        "nothing is typed, so the first press closes it"
    );

    let mut replay = replay.sized(vec2(1600.0, 1000.0));
    replay.app.state.workbench.full_screen_presentation = true;
    replay.app.state.workbench.inspector_visible = true;
    replay.frames(Vec::new());
    let full = |replay: &Replay| replay.app.state.workbench.full_screen_presentation;
    type_into(&mut replay, "Resistance, \u{3a9}", "47");
    escape(&mut replay);
    assert!(full(&replay), "the field has the first Escape");
    assert_eq!(value(&replay.app), before);
    let selected = |replay: &Replay| {
        let editor = &replay.app.state.model.schematic.session.editor;
        !editor.selection.is_empty()
    };
    assert!(selected(&replay), "and nothing else takes it as well");
    escape(&mut replay);
    assert!(
        full(&replay) && !selected(&replay),
        "the selection goes next"
    );
    escape(&mut replay);
    assert!(
        !full(&replay),
        "nothing is left to let go, so full screen ends"
    );
    replay.app.state.workbench.full_screen_presentation = true;
    replay.frames(Vec::new());
    escape(&mut replay);
    assert!(
        !full(&replay),
        "and at the first press where nothing is in use"
    );
}
