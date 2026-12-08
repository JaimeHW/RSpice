//! Sources copied in one project and pasted into another, placed by the
//! click on the canvas: the stimuli they follow come in with them as one
//! step of Undo, a name the project uses for another stimulus is asked
//! about first, and a refusal leaves nothing behind.

use super::super::replay::Replay;
use super::stimulus_exchange::{
    drive_lines, fixture, held, press_button, rc_following, run_deck, source_lines, write_files,
};
use crate::workbench::RSpiceApp;
use egui::accesskit::Role;
use rspice_app_design::workbench::app::dialogs::stimulus_exchange::Stage;
use rspice_app_design::workbench::state::stimulus_editor::write_field;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
use rspice_app_state::state::{Component, ComponentType, Point, SchematicProbe};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::stimulus_library::exchange::ClashChoice;

/// The id of `app`'s drive.
fn drive_id(app: &RSpiceApp) -> u64 {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "VIN")
        .map(|component| component.id)
        .expect("the drive")
}

/// `app`'s drive copied in Design, with the probe marker `probe` when given.
fn copy_the_drive(app: &mut RSpiceApp, probe: Option<u64>) {
    app.state.workbench.workspace = Workspace::Design;
    let drive = drive_id(app);
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_only_component(drive);
    if let Some(probe) = probe {
        selection.select_probe(probe);
    }
    app.execute_command_key(ids::COPY);
}

/// A new project in `app`, saved in a folder of its own, and the folder.
#[cfg(not(target_arch = "wasm32"))]
fn new_saved_project(app: &mut RSpiceApp, tag: &str) -> std::path::PathBuf {
    app.state.create_new_project();
    let path = unique_temp_dir(tag).join("target.rspiceproj");
    assert!(app.state.save_project_to_path(&path), "the project saves");
    path.parent().expect("a folder").to_path_buf()
}

/// `stimulus` with another period, under its own name and id.
fn differing(stimulus: &StimulusDefinition) -> StimulusDefinition {
    let mut other = stimulus.clone();
    write_field(&mut other, "per", "2m");
    other
}

/// `app` in Design, its frames drawn.
fn in_design(app: RSpiceApp) -> Replay {
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    replay.app.state.workbench.activate(Workspace::Design);
    replay.frames(Vec::new());
    replay
}

/// Paste, as Edit, Paste does it.
fn paste(replay: &mut Replay) {
    replay.app.execute_command_key(ids::PASTE);
    replay.frames(Vec::new());
}

/// The click on the canvas that places what floats.
fn place(replay: &mut Replay) {
    replay.click("Schematic canvas", Role::Canvas);
}

/// What the status line says.
fn said(replay: &Replay) -> String {
    replay
        .app
        .state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
        .unwrap_or_default()
}

/// The sheet's sources.
fn components(replay: &Replay) -> Vec<Component> {
    replay
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .clone()
}

/// How many stimuli the project holds.
fn stimuli(replay: &Replay) -> usize {
    replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .len()
}

/// Undo or Redo, as the Edit menu's command.
fn step(replay: &mut Replay, key: CommandKey) {
    replay.app.execute_command_key(key);
    replay.frames(Vec::new());
}

/// A follower copied with a probe marker, pasted into another project and
/// placed by the click: the paste lands, the probe with it, and the drive
/// follows the stimulus it brought.
#[test]
fn a_follower_copied_with_a_probe_lands_in_another_project_on_the_click() {
    let mut app = rc_following("bridge_cal_step");
    let probe = SchematicProbe::new(9001, Point::new(0, 0), "V(out)", None).expect("a probe");
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .probes
        .push(probe);
    app.state.sync_active_schematic_to_workspace();
    copy_the_drive(&mut app, Some(9001));
    app.state.create_new_project();
    let mut replay = in_design(app);

    paste(&mut replay);
    place(&mut replay);
    assert!(
        replay.app.state.design.floating_paste.is_none(),
        "the click places the paste: {}",
        said(&replay)
    );
    let brought = held(&replay.app, "bridge_cal_step").expect("the paste brings the stimulus");
    assert!(
        components(&replay)
            .iter()
            .any(|component| component.follows == Some(brought.id())),
        "the pasted drive follows it: {}",
        said(&replay)
    );
}

/// A follower pasted into another project brings its stimulus and its
/// table; one Undo takes back the paste, the stimulus and the table it kept,
/// and one Redo puts all three back.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_cross_project_paste_and_what_it_brought_go_back_with_one_undo() {
    let mut app = rc_following("bridge_meas_step");
    copy_the_drive(&mut app, None);
    let folder = new_saved_project(&mut app, "stimulus-paste-undo");
    let mut replay = in_design(app);

    paste(&mut replay);
    place(&mut replay);
    let brought = held(&replay.app, "bridge_meas_step").expect("the paste brings the stimulus");
    let kept = folder.join(brought.file_reference());
    assert!(kept.is_file(), "its table is kept");
    assert_eq!(components(&replay).len(), 1, "{}", said(&replay));

    step(&mut replay, ids::UNDO);
    assert!(components(&replay).is_empty(), "Undo takes the paste back");
    assert_eq!(stimuli(&replay), 0, "with the stimulus it brought");
    assert!(!kept.exists(), "and the table it kept");

    step(&mut replay, ids::REDO);
    assert_eq!(components(&replay).len(), 1, "Redo puts the paste back");
    assert!(
        held(&replay.app, "bridge_meas_step").is_some(),
        "and the stimulus"
    );
    assert!(kept.is_file(), "and the table");
}

/// A paste whose stimulus has a name this project uses for another asks
/// first, nothing floating; Paste in the question floats the copy, and the
/// click places it following a renamed copy of the stimulus, this project's
/// own left alone.
#[test]
fn a_paste_whose_stimulus_name_is_taken_asks_then_lands_on_the_click() {
    let mut app = rc_following("bridge_cal_step");
    copy_the_drive(&mut app, None);
    app.state.create_new_project();
    let own = differing(&fixture("bridge_cal_step"));
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(own.clone())
        .expect("the project's own");
    let mut replay = in_design(app);

    paste(&mut replay);
    let exchange = &replay.app.state.design.stimulus_exchange;
    assert!(
        exchange.open && exchange.stage == Stage::Clashes,
        "{}",
        said(&replay)
    );
    assert!(replay.app.state.design.floating_paste.is_none());
    press_button(&mut replay, "Paste");
    assert!(
        replay.app.state.design.floating_paste.is_some(),
        "{}",
        said(&replay)
    );
    place(&mut replay);

    let renamed = held(&replay.app, "bridge_cal_step_2").expect("Rename is the first answer");
    assert_eq!(held(&replay.app, "bridge_cal_step"), Some(own));
    assert!(
        components(&replay)
            .iter()
            .any(|component| component.follows == Some(renamed.id())),
        "{}",
        said(&replay)
    );
}

/// Skip in a paste's question brings nothing, and the pasted source keeps
/// the values it drove with where it was copied.
#[test]
fn skipping_a_stimulus_in_a_paste_leaves_the_source_the_values_it_drove() {
    let mut app = rc_following("bridge_cal_step");
    let lines: Vec<String> = drive_lines(&app)
        .iter()
        .filter(|line| !line.starts_with('*'))
        .map(|line| driven(line))
        .collect();
    copy_the_drive(&mut app, None);
    app.state.create_new_project();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(differing(&fixture("bridge_cal_step")))
        .expect("the project's own");
    let mut replay = in_design(app);

    paste(&mut replay);
    // The row's Action select, opened, and its Skip picked.
    replay.click("Edit Action: Add as bridge_cal_step_2", Role::Button);
    replay.click("Skip, keep its values", Role::Button);
    press_button(&mut replay, "Paste");
    place(&mut replay);

    assert_eq!(stimuli(&replay), 1, "nothing comes in");
    let drive = components(&replay)
        .into_iter()
        .next()
        .expect("the pasted drive");
    assert_eq!(drive.follows, None);
    let deck: Vec<String> = source_lines(&run_deck(&replay.app), &drive.name)
        .iter()
        .filter(|line| !line.starts_with('*'))
        .map(|line| driven(line))
        .collect();
    assert_eq!(deck, lines);
}

/// What a source line drives with: the line without its name and nodes,
/// which differ between the two sheets.
fn driven(line: &str) -> String {
    line.split_whitespace()
        .skip(3)
        .collect::<Vec<_>>()
        .join(" ")
}

/// One copy pasted twice into another project whose folder holds another
/// table of the same file name: the first paste keeps the table under a name
/// of its own; the second asks nothing, and both pasted drives follow the
/// one stimulus the first brought.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_same_copy_pasted_twice_asks_nothing_the_second_time() {
    let mut app = rc_following("bridge_meas_step");
    copy_the_drive(&mut app, None);
    let folder = new_saved_project(&mut app, "stimulus-paste-twice");
    write_files(&folder, &[("data/bridge_step_c07.csv", b"0 9\n1 9\n")]);
    let mut replay = in_design(app);

    paste(&mut replay);
    place(&mut replay);
    let first = held(&replay.app, "bridge_meas_step").expect("the first paste brings it");
    assert_ne!(first.file_reference(), "data/bridge_step_c07.csv");

    paste(&mut replay);
    assert!(
        !replay.app.state.design.stimulus_exchange.open,
        "the stimulus the first paste brought is the one copied"
    );
    place(&mut replay);
    let followers = components(&replay)
        .iter()
        .filter(|component| component.follows == Some(first.id()))
        .count();
    assert_eq!(followers, 2, "{}", said(&replay));
    assert_eq!(stimuli(&replay), 1);
}

/// A copy made in a saved project and pasted after Save As, into the copy
/// the Save As made, whose stimulus was changed there since: the stimuli
/// differ, so the paste asks rather than follow the changed one unseen.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_paste_into_a_save_as_copy_asks_about_a_stimulus_changed_there() {
    let mut app = rc_following("bridge_cal_step");
    let first = unique_temp_dir("stimulus-paste-first").join("first.rspiceproj");
    assert!(
        app.state.save_project_to_path(&first),
        "the first project saves"
    );
    copy_the_drive(&mut app, None);
    let second = unique_temp_dir("stimulus-paste-second").join("second.rspiceproj");
    assert!(app.state.save_project_to_path(&second), "Save As");
    let changed = differing(&held(&app, "bridge_cal_step").expect("the stimulus"));
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .replace(changed)
        .expect("changed in the copy");
    let mut replay = in_design(app);

    paste(&mut replay);
    let exchange = &replay.app.state.design.stimulus_exchange;
    assert!(
        exchange.open && exchange.stage == Stage::Clashes,
        "the paste asks: {}",
        said(&replay)
    );
}

/// A paste whose answers are refused writes nothing: a file stimulus left
/// out keeps no table in the folder when replacing another stimulus is
/// refused, and nothing is pasted or brought.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_refused_paste_keeps_no_table() {
    // The copy: the drive following a table, and a current source following
    // a current pulse named as the target's voltage stimulus is.
    let mut app = rc_following("bridge_meas_step");
    let current = StimulusDefinition::new("bias", ComponentType::CurrentSourcePulse)
        .expect("a current stimulus");
    let source = app
        .state
        .model
        .schematic
        .add_component(ComponentType::CurrentSourcePulse, Point::new(400, 400));
    let placed = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == source)
        .expect("the current source");
    current
        .use_on(placed)
        .expect("it follows the current pulse");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(current)
        .expect("the library takes it");
    app.state.sync_active_schematic_to_workspace();
    app.state.workbench.workspace = Workspace::Design;
    let drive = drive_id(&app);
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_only_component(drive);
    selection.select_component(source);
    app.execute_command_key(ids::COPY);

    // The target: another table under the file stimulus's name, and a
    // voltage stimulus `bias` a placed source follows.
    let folder = new_saved_project(&mut app, "stimulus-paste-refused");
    let mut table = fixture("bridge_meas_step");
    table = differing(&table);
    let bias =
        StimulusDefinition::new("bias", ComponentType::VoltageSource).expect("a voltage stimulus");
    let follower = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSource, Point::new(0, 0));
    let placed = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == follower)
        .expect("the follower");
    bias.use_on(placed).expect("it follows bias");
    let library = &mut app.state.model.workspace.content.stimulus_library;
    library.insert(table).expect("the table stimulus");
    library.insert(bias).expect("bias");
    app.state.sync_active_schematic_to_workspace();
    let before = components_of(&app);
    let mut replay = in_design(app);

    paste(&mut replay);
    let exchange = &mut replay.app.state.design.stimulus_exchange;
    assert!(
        exchange.open,
        "both names are asked about: {}",
        said(&replay)
    );
    let choices: Vec<ClashChoice> = exchange
        .arrivals
        .iter()
        .map(|arrival| {
            if arrival.stimulus.name() == "bias" {
                ClashChoice::Replace
            } else {
                ClashChoice::Skip
            }
        })
        .collect();
    exchange.choices = choices;
    press_button(&mut replay, "Paste");
    if replay.app.state.design.floating_paste.is_some() {
        place(&mut replay);
    }

    assert_eq!(components(&replay), before, "nothing is pasted");
    assert_eq!(stimuli(&replay), 2, "nothing comes in");
    let data = folder.join("data");
    let kept: Vec<_> = std::fs::read_dir(&data)
        .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    assert!(
        kept.is_empty(),
        "no table is kept: {kept:?}: {}",
        said(&replay)
    );
}

/// The sheet's sources in `app`.
fn components_of(app: &RSpiceApp) -> Vec<Component> {
    app.state.model.schematic.document().components.clone()
}
