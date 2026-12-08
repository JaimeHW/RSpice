//! A PWL stimulus's point table, pressed and typed through whole frames of the
//! application: a cell typed into keeps the plot drawn, two spreadsheet
//! columns paste as rows, and a long table is entered and edited from the
//! keyboard alone.

use egui::accesskit::Role;
use egui::{Key, Modifiers};

use super::super::replay::{Control, PRIMARY, Replay};
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::state::stimulus_editor::read_field;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::stimulus_library::fixtures;
use rspice_app_state::workbench::workspace::Workspace;

/// A project holding the fixture library, open in the Stimulus Library on
/// the one-millisecond ramp, whose table is `0 0 1m 5 6m 5`.
fn ramp() -> Replay {
    let folder = unique_temp_dir("stimulus-point-table");
    let mut app = RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    assert!(
        app.state
            .save_project_to_path(&folder.join("bench.rspiceproj")),
        "the project saves"
    );
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("vdd_ramp_1ms".to_owned());
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    replay
}

/// The ramp's points as the stimulus holds them.
fn points(replay: &Replay) -> String {
    let held = replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("vdd_ramp_1ms")
        .expect("fixture");
    read_field(held, "pwl_data")
}

/// What the plot says it draws: the waveform, announced as the plot's
/// graphics document, or why there is none, announced as an image.
fn plot(controls: &[Control]) -> String {
    let announced = |role| controls.iter().find(|control| control.role == role);
    announced(Role::GraphicsDocument)
        .or_else(|| announced(Role::Image))
        .map(|control| control.label.clone())
        .expect("the plot is announced")
}

/// Paste `text` as the clipboard gives it.
fn paste(replay: &mut Replay, text: &str) -> Vec<Control> {
    replay.frames(vec![egui::Event::Paste(text.to_owned())])
}

/// A reader who empties a cell to type a new value is mid-edit: the plot
/// goes on drawing the table as it stands rather than refusing it.
#[test]
fn a_cell_emptied_to_type_a_new_value_leaves_the_plot_drawn() {
    let mut replay = ramp();
    let before = plot(&replay.frames(Vec::new()));
    assert!(before.starts_with("Engine-evaluated waveform"), "{before}");

    replay.click("Edit Time: 6m", Role::Button);
    replay.key(Key::A, PRIMARY);
    let emptied = replay.key(Key::Backspace, Modifiers::NONE);
    assert!(
        replay
            .app
            .state
            .design
            .stimulus_editor
            .pending_field()
            .is_some(),
        "the cell is being typed into"
    );
    assert_eq!(plot(&emptied), before, "the plot still draws the table");

    replay.type_text("4m");
    let typed = replay.frames(Vec::new());
    assert!(plot(&typed).starts_with("Engine-evaluated waveform"));
    replay.key(Key::Enter, Modifiers::NONE);
    assert_eq!(points(&replay), "0 0 1m 5 4m 5");
}

/// Two columns copied from a spreadsheet, under a header line, paste as one
/// point a line over the selected rows.
#[test]
fn two_spreadsheet_columns_paste_as_rows() {
    let mut replay = ramp();
    replay.click("Edit Time: 0", Role::Button);
    replay.key(Key::Escape, Modifiers::NONE);
    replay.key(Key::A, PRIMARY);
    paste(
        &mut replay,
        "time\tvoltage\r\n0\t0\r\n1m\t3.3\r\n2m\t3.3\r\n3m\t0\r\n",
    );
    assert_eq!(points(&replay), "0 0 1m 3.3 2m 3.3 3m 0");
}

/// A two-hundred-point table pasted in, then edited by keys alone: Down
/// and Enter open a cell, Tab goes across, Enter goes down, Alt+Down moves a
/// row and Delete removes it.
#[test]
fn a_long_table_is_pasted_in_and_edited_from_the_keyboard() {
    let mut replay = ramp();
    let lines = (0..200)
        .map(|index| format!("{index}u\t{}", index % 2))
        .collect::<Vec<_>>()
        .join("\n");
    replay.click("Edit Time: 0", Role::Button);
    replay.key(Key::Escape, Modifiers::NONE);
    replay.key(Key::A, PRIMARY);
    paste(&mut replay, &lines);
    let pasted = points(&replay);
    assert_eq!(pasted.split_whitespace().count(), 400, "200 points");
    assert!(pasted.starts_with("0u 0 1u 1 2u 0 3u 1 4u 0"), "{pasted}");

    replay.key(Key::ArrowDown, Modifiers::NONE);
    replay.key(Key::Enter, Modifiers::NONE);
    replay.type_text("500n");
    replay.key(Key::Tab, Modifiers::NONE);
    replay.type_text("7");
    replay.key(Key::Enter, Modifiers::NONE);
    replay.key(Key::Escape, Modifiers::NONE);
    assert!(
        points(&replay).starts_with("0u 0 500n 7 2u 0 3u 1"),
        "{}",
        points(&replay)
    );

    replay.key(Key::ArrowDown, Modifiers::ALT);
    assert!(
        points(&replay).starts_with("0u 0 500n 7 3u 1 2u 0 4u 0"),
        "{}",
        points(&replay)
    );
    replay.key(Key::Delete, Modifiers::NONE);
    let edited = points(&replay);
    assert!(edited.starts_with("0u 0 500n 7 3u 1 4u 0"), "{edited}");
    assert_eq!(edited.split_whitespace().count(), 398, "199 points");
}

/// Delete acts on the selected points, and with none selected it does
/// nothing.
#[test]
fn delete_waits_for_a_selection() {
    let mut replay = ramp();
    let controls = replay.frames(Vec::new());
    let delete = controls
        .iter()
        .find(|control| control.label == "Delete" && control.role == Role::Button)
        .expect("Delete is on the bar");
    let at = delete.center;
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(at), press(true)]);
    replay.frames(vec![press(false)]);
    assert_eq!(points(&replay), "0 0 1m 5 6m 5", "nothing was selected");
}

/// A cell whose entry was refused shows what was typed only while the rows
/// stay as they were: once a row above it is deleted, the point that moved
/// into its place shows its own time.
#[test]
fn a_refused_entry_does_not_follow_its_cell_onto_another_point() {
    let mut replay = ramp();
    replay.click("Edit Time: 0", Role::Button);
    replay.key(Key::Escape, Modifiers::NONE);
    replay.key(Key::A, PRIMARY);
    paste(&mut replay, "0\t0\n1m\t1\n2m\t2\n3m\t3");
    assert_eq!(points(&replay), "0 0 1m 1 2m 2 3m 3");

    replay.click("Edit Time: 2m", Role::Button);
    replay.key(Key::A, PRIMARY);
    replay.key(Key::Backspace, Modifiers::NONE);
    let refused = replay.key(Key::Enter, Modifiers::NONE);
    assert!(
        !refused
            .iter()
            .any(|control| control.label == "Edit Time: 2m"),
        "the refused cell shows what was typed"
    );

    replay.key(Key::ArrowUp, Modifiers::NONE);
    replay.key(Key::ArrowUp, Modifiers::NONE);
    let deleted = replay.key(Key::Delete, Modifiers::NONE);
    assert_eq!(points(&replay), "1m 1 2m 2 3m 3");
    let times = deleted
        .iter()
        .filter(|control| control.role == Role::Button && control.label.starts_with("Edit Time"))
        .map(|control| control.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        times,
        ["Edit Time: 1m", "Edit Time: 2m", "Edit Time: 3m"],
        "every point shows its own time"
    );
}

/// A time that goes back is stated in the editor as the table's own two
/// sentences, with no source in front of them: the reader is already looking
/// at the stimulus they are about.
#[test]
fn a_time_that_goes_back_is_stated_in_plain_sentences() {
    let mut replay = ramp();
    replay.click("Edit Time: 6m", Role::Button);
    replay.key(Key::A, PRIMARY);
    replay.type_text("500u");
    let blocked = replay.key(Key::Enter, Modifiers::NONE);
    assert_eq!(points(&replay), "0 0 1m 5 500u 5");
    assert_eq!(
        plot(&blocked),
        "Point 3's time, 500u, is before point 2's, 1m. Make it 1m or later."
    );
}

/// A long table is read once per change rather than once per frame: a frame
/// that changes nothing reads none of its points again, nor the parameter
/// text they are filed in, whether or not a cell is open.
#[test]
fn a_frame_that_changes_nothing_reads_no_point_of_a_long_table() {
    use rspice_app_design::workbench::state::stimulus_editor::write_field;
    use rspice_design_model::work_tally;

    let mut replay = ramp();
    let long = (0..100_000)
        .map(|index| format!("{index}u {}", index % 2))
        .collect::<Vec<_>>()
        .join(" ");
    let library = &mut replay.app.state.model.workspace.content.stimulus_library;
    let mut held = library.by_name("vdd_ramp_1ms").cloned().expect("fixture");
    write_field(&mut held, "pwl_data", &long);
    library
        .replace(held)
        .expect("the library takes the long table");

    let idle = |replay: &mut Replay| {
        replay.frames(Vec::new());
        let _ = work_tally::take();
        replay.frame(Vec::new());
        work_tally::take()
    };
    let work = idle(&mut replay);
    assert!(
        work.pwl_bytes_read < long.len() && work.parameter_bytes_read < long.len(),
        "an idle frame read the table again: {work:?}"
    );

    replay.click("Edit Time: 1u", Role::Button);
    replay.type_text("5");
    let work = idle(&mut replay);
    assert!(
        work.pwl_bytes_read < long.len() && work.parameter_bytes_read < long.len(),
        "a frame with a cell open read the table again: {work:?}"
    );
}
