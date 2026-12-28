//! A stimulus's fields and its Delete, pressed and typed through whole frames
//! of the application: what was typed is in the stimulus it was typed into
//! whichever way the reader moves on, Escape drops it, and deleting a
//! stimulus sources follow asks first on every route.

use egui::accesskit::Role;
use egui::{Key, Modifiers};

use super::super::replay::{Control, PRIMARY, Replay, only};
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::app::actions::stimulus::DELETE_IN_USE;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_design::workbench::surfaces::stimulus::tests::follower;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::stimulus_library::definition::StimulusId;
use rspice_app_state::state::stimulus_library::fixtures;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// A project holding the fixture library, saved in a folder of its own so
/// Save writes its file and never asks where, open in the Stimulus Library
/// on `selection`.
fn library_on(selection: &str) -> Replay {
    let folder = unique_temp_dir("stimulus-fields");
    let mut app = RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    assert!(
        app.state
            .save_project_to_path(&folder.join("bench.rspiceproj")),
        "the project saves"
    );
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some(selection.to_owned());
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    replay
}

/// The id of the stimulus the library holds under `name`, if any.
fn stimulus(replay: &Replay, name: &str) -> Option<StimulusId> {
    replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .map(|held| held.id())
}

/// Press into the name field, and type `text` at the end of the name without
/// leaving the field.
fn type_after_the_name(replay: &mut Replay, text: &str) {
    replay.click("Name", Role::TextInput);
    replay.key(Key::End, Modifiers::NONE);
    replay.type_text(text);
    assert!(
        replay
            .app
            .state
            .design
            .stimulus_editor
            .pending_field()
            .is_some(),
        "the name is being typed"
    );
}

/// Press the control whose name begins `name`: a stimulus's row, which
/// announces what it is after its name.
fn press_starting(replay: &mut Replay, name: &str) -> Vec<Control> {
    let controls = replay.frames(Vec::new());
    let at = controls
        .iter()
        .find(|control| control.label.starts_with(name) && control.role != Role::TextInput)
        .unwrap_or_else(|| {
            panic!(
                "nothing is named {name:?}: {:?}",
                controls
                    .iter()
                    .map(|control| control.label.as_str())
                    .collect::<Vec<_>>()
            )
        })
        .center;
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(at), press(true)]);
    replay.frames(vec![press(false)])
}

/// Escape drops what was typed: the stimulus keeps its name, the field shows
/// it again, and there is nothing to undo.
#[test]
fn escape_leaves_the_name_the_stimulus_had() {
    let mut replay = library_on("bridge_cal_step");
    type_after_the_name(&mut replay, "_v2");
    let shown = replay.key(Key::Escape, Modifiers::NONE);

    assert!(stimulus(&replay, "bridge_cal_step").is_some());
    assert!(stimulus(&replay, "bridge_cal_step_v2").is_none());
    assert_eq!(
        only(&shown, "Name", Role::TextInput).value,
        "bridge_cal_step"
    );
    assert!(!replay.app.state.model.can_undo_project_design());
}

/// Pressing another stimulus's row commits what was typed into the one it
/// was typed into, and the one selected next keeps its own name.
#[test]
fn a_typed_name_is_committed_when_another_stimulus_is_selected() {
    let mut replay = library_on("bridge_cal_step");
    type_after_the_name(&mut replay, "_v2");
    press_starting(&mut replay, "sensor_diff_1k");

    assert!(stimulus(&replay, "bridge_cal_step_v2").is_some());
    assert!(stimulus(&replay, "sensor_diff_1k").is_some());
    assert_eq!(
        replay
            .app
            .state
            .design
            .selected_stimulus_definition
            .as_deref(),
        Some("sensor_diff_1k")
    );
}

/// Moving to another workspace commits what was typed, whether by the rail
/// or by a route that moves the reader without pressing anything here.
#[test]
fn a_typed_name_is_committed_when_the_reader_moves_to_another_workspace() {
    let mut replay = library_on("bridge_cal_step");
    type_after_the_name(&mut replay, "_v2");
    replay.click("Schematic", Role::Button);
    assert_eq!(replay.app.state.workbench.workspace, Workspace::Design);
    assert!(stimulus(&replay, "bridge_cal_step_v2").is_some());

    let mut replay = library_on("bridge_cal_step");
    type_after_the_name(&mut replay, "_v3");
    replay.app.state.workbench.activate(Workspace::Design);
    replay.frames(Vec::new());
    assert!(stimulus(&replay, "bridge_cal_step_v3").is_some());
}

/// Undo's and Redo's keys reach the library: Undo takes back the name the
/// reader committed with Enter, and Redo puts it back.
#[test]
fn the_undo_and_redo_keys_take_the_librarys_step() {
    let mut replay = library_on("bridge_cal_step");
    type_after_the_name(&mut replay, "_v2");
    replay.key(Key::Enter, Modifiers::NONE);
    assert!(
        stimulus(&replay, "bridge_cal_step_v2").is_some(),
        "Enter commits"
    );

    replay.key(Key::Z, PRIMARY);
    assert!(stimulus(&replay, "bridge_cal_step").is_some(), "Ctrl+Z");
    assert!(stimulus(&replay, "bridge_cal_step_v2").is_none());

    replay.key(Key::Y, PRIMARY);
    assert!(stimulus(&replay, "bridge_cal_step_v2").is_some(), "Ctrl+Y");
}

/// A command run while the name is being typed acts on the name typed:
/// Duplicate copies the stimulus under it.
#[test]
fn a_command_acts_on_the_name_being_typed() {
    let mut replay = library_on("bridge_cal_step");
    type_after_the_name(&mut replay, "_v2");
    replay
        .app
        .execute_command_key(DesignCommand::DuplicateStimulusDefinition.key());
    replay.frames(Vec::new());

    assert!(stimulus(&replay, "bridge_cal_step_v2").is_some());
    assert!(stimulus(&replay, "bridge_cal_step_v2_copy").is_some());
}

/// Save, Close project and Exit find the typed name in the stimulus: Save
/// writes it, and Close and Exit ask about it as the unsaved change it is.
#[test]
fn a_typed_name_is_in_the_stimulus_when_save_close_or_exit_runs() {
    use crate::workbench::commands::vocabulary::ShellCommand;
    use rspice_app_project::workbench::project::commands::ProjectCommand;
    use rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes;

    let mut replay = library_on("bridge_cal_step");
    type_after_the_name(&mut replay, "_v2");
    replay.app.execute_command_key(ids::SAVE);
    replay.frames(Vec::new());
    assert!(stimulus(&replay, "bridge_cal_step_v2").is_some(), "Save");
    assert!(
        !has_unsaved_changes(&replay.app.state),
        "Save wrote the typed name"
    );

    for (route, command) in [
        ("Close project", ProjectCommand::CloseProject.key()),
        ("Exit", ShellCommand::Exit.key()),
    ] {
        let mut replay = library_on("bridge_cal_step");
        type_after_the_name(&mut replay, "_v3");
        replay.app.execute_command_key(command);
        replay.frames(Vec::new());
        assert!(stimulus(&replay, "bridge_cal_step_v3").is_some(), "{route}");
        let workbench = &replay.app.state.workbench;
        assert!(
            workbench.confirmation_dialog.pending_action.is_some()
                || workbench.project_review_dialog.request.is_some(),
            "{route} does not ask about the unsaved name"
        );
    }
}

/// The Delete key, the command (the toolbar's, the palette's and the
/// menu's) and the row's menu all ask before deleting a stimulus a source
/// follows, naming the source. The answer that deletes gives the
/// source the stimulus's values, and one Undo brings back both.
#[test]
fn every_route_to_delete_a_stimulus_in_use_asks_first() {
    type Route = (&'static str, fn(&mut Replay));
    let routes: [Route; 3] = [
        ("the Delete key", |replay| {
            replay.key(Key::Delete, Modifiers::NONE);
        }),
        ("the command", |replay| {
            replay
                .app
                .execute_command_key(DesignCommand::DeleteStimulusDefinition.key());
        }),
        ("the row's menu", |replay| {
            let row = replay
                .frames(Vec::new())
                .into_iter()
                .find(|control| control.label.starts_with("bridge_cal_step,"))
                .expect("the stimulus's row");
            replay.press_with(row.center, egui::PointerButton::Secondary, Modifiers::NONE);
            replay.click("Delete", Role::Button);
        }),
    ];
    for (route, take) in routes {
        let mut replay = library_on("bridge_cal_step");
        let id = follower(&mut replay.app.state.model, "bridge_cal_step", "V1");
        replay.app.state.sync_active_schematic_to_workspace();
        let held = stimulus(&replay, "bridge_cal_step").expect("fixture");
        take(&mut replay);
        let asked = replay.frames(Vec::new());

        assert_eq!(
            stimulus(&replay, "bridge_cal_step"),
            Some(held),
            "{route} deleted before asking"
        );
        assert!(
            asked
                .iter()
                .any(|control| control.label.starts_with("V1 in ")
                    || control.value.starts_with("V1 in ")),
            "{route}: the question does not name V1; asking {:?}; shown {:?}",
            replay.app.state.design.stimulus_editor.pending_delete(),
            asked
                .iter()
                .map(|control| format!("{} | {}", control.label, control.value))
                .filter(|said| said.contains("V1") || said.contains("elete"))
                .collect::<Vec<_>>()
        );
        only(&asked, DELETE_IN_USE, Role::Button);

        replay.click(DELETE_IN_USE, Role::Button);
        assert_eq!(stimulus(&replay, "bridge_cal_step"), None, "{route}");
        let follows = |replay: &Replay| {
            replay
                .app
                .state
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == id)
                .and_then(|component| component.follows)
        };
        assert_eq!(follows(&replay), None, "{route}: V1 holds its own values");

        replay.app.execute_command_key(ids::UNDO);
        assert_eq!(stimulus(&replay, "bridge_cal_step"), Some(held), "{route}");
        assert_eq!(follows(&replay), Some(held), "{route}: V1 follows it again");
    }
}

/// A project open read-only draws the stimulus's name as the fact it is,
/// with no field to type into.
#[test]
fn a_read_only_project_draws_the_name_as_a_fact() {
    let mut replay = library_on("bridge_cal_step");
    replay.app.state.model.safe_mode.active = true;
    replay
        .app
        .state
        .model
        .safe_mode
        .applied
        .open_project_read_only = true;
    let shown = replay.frames(Vec::new());

    assert!(
        !shown
            .iter()
            .any(|control| control.label == "Name" && control.role == Role::TextInput),
        "a read-only name is a field"
    );
    assert!(
        shown
            .iter()
            .any(|control| control.value == "Name: bridge_cal_step"),
        "the name is not stated"
    );
}

/// A tap presses and releases in one frame. A tap on Delete while a point's
/// cell holds what was typed commits the cell into the table it was typed
/// into, then deletes the point: the point that moves into its slot keeps
/// its own value.
#[test]
fn a_tap_on_delete_commits_the_cell_first_and_overwrites_no_other_point() {
    use rspice_app_design::workbench::state::stimulus_editor::read_field;

    let mut replay = library_on("vdd_ramp_1ms");
    // Point 2's level: the first of the two cells that read 5.
    let cell = replay
        .frames(Vec::new())
        .into_iter()
        .filter(|control| control.label == "Edit Level: 5" && control.role == Role::Button)
        .map(|control| control.center)
        .min_by(|a, b| a.y.total_cmp(&b.y))
        .expect("point 2's level");
    let press = |pressed| egui::Event::PointerButton {
        pos: cell,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(cell), press(true)]);
    replay.frames(vec![press(false)]);
    replay.key(Key::End, Modifiers::NONE);
    replay.key(Key::Backspace, Modifiers::NONE);
    replay.type_text("3.3");
    let at = only(&replay.frames(Vec::new()), "Delete", Role::Button).center;
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![
        egui::Event::PointerMoved(at),
        press(true),
        press(false),
    ]);

    let held = replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("vdd_ramp_1ms")
        .expect("fixture");
    assert_eq!(
        read_field(held, "pwl_data"),
        "0 0 6m 5",
        "point 2 went, and point 3 kept its level"
    );
}

/// The frequency and the duty cycle of a pulse of 3 us are shown rounded, as
/// 333.333k and 33.333. Visiting them, and every other field, writes nothing:
/// the preview, the period and the width stay, and there is nothing to undo.
#[test]
fn fields_that_are_only_visited_change_nothing() {
    use rspice_app_design::workbench::state::stimulus_editor::write_field;

    let mut replay = library_on("bridge_cal_step");
    let id = stimulus(&replay, "bridge_cal_step").expect("the pulse");
    let library = &mut replay.app.state.model.workspace.content.stimulus_library;
    let pulse = library.get_mut(id).expect("the pulse");
    for (field, value) in [("per", "3u"), ("pw", "1u")] {
        write_field(pulse, field, value);
    }
    let held = pulse.clone();
    let controls = replay.frames(Vec::new());
    let frequency = controls
        .iter()
        .find(|control| control.role == Role::TextInput && control.label.starts_with("Frequency"))
        .unwrap_or_else(|| panic!("no frequency field: {controls:?}"))
        .label
        .clone();
    replay.click(&frequency, Role::TextInput);
    let state = &replay.app.state;
    assert!(
        state.design.stimulus_editor.pending_field().is_some(),
        "the field has the keyboard"
    );
    assert_eq!(state.design.stimulus_editor.live_record(&held), held);
    for _ in 0..24 {
        replay.key(Key::Tab, Modifiers::NONE);
    }
    let state = &replay.app.state;
    assert_eq!(
        state.model.workspace.content.stimulus_library.get(id),
        Some(&held)
    );
    assert!(state.model.project_undo_sequence().is_none());
}

/// A source that follows a stimulus is renamed in the inspector as any other
/// part is, and goes on following.
#[test]
fn a_source_that_follows_a_stimulus_is_renamed_in_the_inspector() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    app.state.workbench.activate(Workspace::Design);
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    replay.click("Name", Role::TextInput);
    replay.key(Key::End, Modifiers::NONE);
    replay.type_text("in");
    let controls = replay.frames(Vec::new());
    assert!(
        !controls
            .iter()
            .any(|control| control.label == "Discard inspector draft"),
        "nothing changed under the edit"
    );
    replay.key(Key::Enter, Modifiers::NONE);
    replay.frames(Vec::new());
    let document = replay.app.state.model.schematic.document();
    let source = document
        .components
        .iter()
        .find(|component| component.id == id)
        .expect("the source");
    assert_eq!(source.name, "V1in");
    assert_eq!(source.follows, stimulus(&replay, "bridge_cal_step"));
}
