//! The stimulus library's changes as steps of the one Undo, beside the
//! drawing's: taken through the application's own Undo and Redo.

use super::stimulus_surface::seeded;
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::surfaces::stimulus::tests::follower;
use rspice_app_state::state::stimulus_library::definition::StimulusId;
use rspice_app_state::state::{Component, ComponentType, Point, parse_params_string};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// The source `id` as the drawing in front holds it.
fn placed(app: &RSpiceApp, id: u64) -> Component {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .cloned()
        .expect("the source")
}

/// The id of the library's stimulus `name`, if it holds one.
fn stimulus(app: &RSpiceApp, name: &str) -> Option<StimulusId> {
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .map(|held| held.id())
}

/// Take one step of the application's own Undo (or Redo) from `workspace`.
fn step(app: &mut RSpiceApp, workspace: Workspace, undo: bool) {
    app.state.workbench.workspace = workspace;
    app.execute_command_key(if undo { ids::UNDO } else { ids::REDO });
}

/// Saving a source as a stimulus is one step: one Undo takes the new
/// stimulus out of the library and gives the source its own values back, so
/// a second save under the same name is not refused for a name nothing uses.
#[test]
fn saving_a_source_as_a_stimulus_is_one_undo_step() {
    use rspice_app_design::workbench::app::dialogs::stimulus_link::{
        StimulusLinkMode, commit_save, open_stimulus_link,
    };

    let mut app = RSpiceApp::test_instance();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePulse, Point::new(40, 40));
    let local = placed(&app, id);
    let save = |app: &mut RSpiceApp| {
        open_stimulus_link(
            &mut app.state.design.stimulus_link,
            &app.state.model,
            id,
            StimulusLinkMode::Save,
        )
        .expect("opens");
        app.state.design.stimulus_link.name = "bench_clock".to_owned();
        commit_save(
            &app.state.design.stimulus_link,
            &mut app.state.design.selected_stimulus_definition,
            &mut app.state.model,
            id,
        )
    };
    save(&mut app).expect("the save commits");
    let saved = stimulus(&app, "bench_clock").expect("saved");
    assert_eq!(placed(&app, id).follows, Some(saved));

    step(&mut app, Workspace::Design, true);
    assert_eq!(stimulus(&app, "bench_clock"), None, "the stimulus went");
    let undone = placed(&app, id);
    assert_eq!(undone.follows, None, "the source follows nothing");
    assert_eq!(
        parse_params_string(&undone.params),
        parse_params_string(&local.params)
    );
    assert_eq!(undone.value, local.value);

    step(&mut app, Workspace::Design, false);
    assert_eq!(stimulus(&app, "bench_clock"), Some(saved));
    assert_eq!(placed(&app, id).follows, Some(saved));

    step(&mut app, Workspace::Design, true);
    save(&mut app).expect("the name is free again");
}

/// The review's sequence: a follower made a local copy, then its stimulus
/// deleted. Undo takes the delete back first, as the newer step, so the
/// next Undo leaves the source following a stimulus the project holds.
#[test]
fn undo_after_a_local_copy_and_a_delete_restores_the_stimulus_first() {
    let mut app = seeded("bridge_cal_step");
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    let held = stimulus(&app, "bridge_cal_step").expect("fixture");
    let drive = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .driven(&placed(&app, id))
        .into_owned();

    app.state.model.make_local_copy(id).expect("local copy");
    app.state.model.delete_stimulus(held).expect("deleted");
    assert_eq!(stimulus(&app, "bridge_cal_step"), None);

    step(&mut app, Workspace::Design, true);
    assert_eq!(
        stimulus(&app, "bridge_cal_step"),
        Some(held),
        "the stimulus came back first, under its own id"
    );
    assert_eq!(placed(&app, id).follows, None, "the copy is still local");

    step(&mut app, Workspace::Design, true);
    let restored = placed(&app, id);
    assert_eq!(restored.follows, Some(held));
    assert_eq!(
        *app.state
            .model
            .workspace
            .content
            .stimulus_library
            .driven(&restored),
        drive,
        "it drives what it drove"
    );
}

/// Deleting a stimulus in use gives its users their own values in the same
/// step, and one Undo brings back the stimulus and every user's link.
#[test]
fn undoing_a_delete_brings_back_the_stimulus_and_its_users_links() {
    let mut app = seeded("bridge_cal_step");
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    let held = stimulus(&app, "bridge_cal_step").expect("fixture");
    let following = placed(&app, id);
    let drive = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .driven(&following)
        .into_owned();

    assert_eq!(app.state.model.delete_stimulus(held), Ok(1));
    let local = placed(&app, id);
    assert_eq!(local.follows, None);
    assert_eq!(
        parse_params_string(&local.params),
        parse_params_string(&drive.params),
        "the user keeps what it drove"
    );

    step(&mut app, Workspace::Stimulus, true);
    assert_eq!(stimulus(&app, "bridge_cal_step"), Some(held));
    assert_eq!(placed(&app, id), following, "the link is back");

    step(&mut app, Workspace::Stimulus, false);
    assert_eq!(stimulus(&app, "bridge_cal_step"), None);
    assert_eq!(placed(&app, id).follows, None);
}

/// A project opened read-only refuses a library change with the notice's
/// sentence, as every other workspace does, and the library is unchanged.
#[test]
fn a_read_only_project_refuses_a_library_change() {
    let mut app = seeded("bridge_cal_step");
    app.state.model.safe_mode.active = true;
    app.state.model.safe_mode.applied.open_project_read_only = true;
    let before = app.state.model.workspace.content.stimulus_library.clone();
    let held = stimulus(&app, "bridge_cal_step").expect("fixture");

    assert_eq!(
        app.state.model.delete_stimulus(held),
        Err("The project is open read-only, so its stimuli cannot be changed.".to_owned())
    );
    assert_eq!(app.state.model.workspace.content.stimulus_library, before);
}

/// Every change to the stimuli is one step: New, Duplicate, a rename, a type
/// change and a field edit are taken back one at a time, newest first, and
/// put back in the order they were made.
#[test]
fn undo_and_redo_take_every_library_change_one_step_at_a_time() {
    use rspice_app_design::workbench::app::actions::stimulus as verbs;
    use rspice_app_design::workbench::design::commands::DesignCommand;
    use rspice_app_state::state::stimulus_library::definition::StimulusFamily;

    let mut app = seeded("bridge_cal_step");
    let library = |app: &RSpiceApp| app.state.model.workspace.content.stimulus_library.clone();
    let mut states = vec![library(&app)];

    app.execute_command_key(DesignCommand::NewStimulusDefinition.key());
    states.push(library(&app));
    app.execute_command_key(DesignCommand::DuplicateStimulusDefinition.key());
    states.push(library(&app));
    verbs::edit_name(
        &mut app.state.design.selected_stimulus_definition,
        &mut app.state.model,
        &mut app.state.workbench,
        "bench_edge",
    );
    states.push(library(&app));
    verbs::edit_family(
        app.state.design.selected_stimulus_definition.as_deref(),
        &mut app.state.model,
        &mut app.state.workbench,
        StimulusFamily::Sin,
    );
    states.push(library(&app));
    let edited = stimulus(&app, "bench_edge").expect("renamed");
    verbs::edit_field(
        edited,
        &mut app.state.model,
        &mut app.state.workbench,
        "td",
        "5u",
    );
    states.push(library(&app));
    for (index, pair) in states.windows(2).enumerate() {
        assert_ne!(pair[0], pair[1], "change {index} changed nothing");
    }

    for expected in states.iter().rev().skip(1) {
        step(&mut app, Workspace::Stimulus, true);
        assert_eq!(&library(&app), expected);
    }
    assert!(
        !app.command_availability(ids::UNDO).is_available(),
        "every change was taken back"
    );
    for expected in states.iter().skip(1) {
        step(&mut app, Workspace::Stimulus, false);
        assert_eq!(&library(&app), expected);
    }
}

/// Undo in the Stimulus Library takes only a change to the stimuli, and only
/// while it is the newest step: with none, or with a drawing step newer, it
/// is off and leaves every sheet as it is. The drawing's own Undo takes the
/// drawing's step, and then the library's is the newest again.
#[test]
fn undo_in_the_library_takes_a_library_step_and_never_a_sheet() {
    use rspice_app_design::workbench::app::actions::stimulus as verbs;

    let mut app = seeded("bridge_cal_step");
    let parts = |app: &RSpiceApp| app.state.model.schematic.document().components.len();
    let empty = parts(&app);
    let schematic = &mut app.state.model.schematic;
    schematic.begin_operation("place resistor");
    schematic.add_component(ComponentType::Resistor, Point::new(40, 40));
    assert!(schematic.end_operation());
    assert!(
        app.state.model.schematic.can_undo(),
        "the placement is a step"
    );

    app.state.workbench.workspace = Workspace::Stimulus;
    assert!(!app.command_availability(ids::UNDO).is_available());
    app.execute_command_key(ids::UNDO);
    assert_eq!(parts(&app), empty + 1, "the sheet keeps its resistor");

    let held = stimulus(&app, "bridge_cal_step").expect("fixture");
    let before = app.state.model.workspace.content.stimulus_library.clone();
    verbs::edit_field(
        held,
        &mut app.state.model,
        &mut app.state.workbench,
        "td",
        "9u",
    );
    let schematic = &mut app.state.model.schematic;
    schematic.begin_operation("place capacitor");
    schematic.add_component(ComponentType::Capacitor, Point::new(80, 40));
    assert!(schematic.end_operation());
    app.state.workbench.workspace = Workspace::Stimulus;
    assert!(
        !app.command_availability(ids::UNDO).is_available(),
        "the drawing's step is newer than the library's"
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(parts(&app), empty + 2);

    step(&mut app, Workspace::Design, true);
    assert_eq!(
        parts(&app),
        empty + 1,
        "the drawing's Undo took the capacitor"
    );
    app.state.workbench.workspace = Workspace::Stimulus;
    assert!(app.command_availability(ids::UNDO).is_available());
    step(&mut app, Workspace::Stimulus, true);
    assert_eq!(app.state.model.workspace.content.stimulus_library, before);
    assert_eq!(
        parts(&app),
        empty + 1,
        "and the library's took nothing from the sheet"
    );
}

/// Deleting a stimulus nothing follows asks nothing, and one Undo brings it
/// back.
#[test]
fn deleting_an_unused_stimulus_asks_nothing_and_undo_brings_it_back() {
    use rspice_app_design::workbench::design::commands::DesignCommand;

    let mut app = seeded("bridge_cal_step");
    let held = stimulus(&app, "bridge_cal_step").expect("fixture");
    app.execute_command_key(DesignCommand::DeleteStimulusDefinition.key());
    assert!(app.state.design.stimulus_editor.pending_delete().is_empty());
    assert_eq!(stimulus(&app, "bridge_cal_step"), None, "deleted at once");

    step(&mut app, Workspace::Stimulus, true);
    assert_eq!(stimulus(&app, "bridge_cal_step"), Some(held));
}

/// A new project shows nothing of the last one's library: no selection, no
/// text being typed, no thumbnail, no scope and no filter.
#[test]
fn a_new_project_keeps_nothing_of_the_last_ones_library() {
    use crate::workbench::app_state::services_access::reset_for_new_project;
    use rspice_app_design::workbench::docks::navigator::stimulus_browser_state::StimulusScope;
    use rspice_app_state::simulation::stimulus_realize::PreviewTiming;

    let mut app = seeded("bridge_cal_step");
    let held = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("bridge_cal_step")
        .cloned()
        .expect("fixture");
    app.state
        .design
        .stimulus_editor
        .set_field_text(held.id(), "td", "3u".to_owned());
    app.state.design.stimulus_browser.scope = StimulusScope::Unused;
    app.state.workbench.set_navigator_filter("bridge");
    let library = app.state.model.workspace.content.stimulus_library.clone();
    app.state.design.stimulus_browser.minis(
        &library,
        None,
        PreviewTiming::default(),
        &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none(),
    );
    assert!(app.state.design.stimulus_browser.mini(&held).is_some());

    reset_for_new_project(&mut app.state);

    let design = &app.state.design;
    assert_eq!(design.selected_stimulus_definition, None);
    assert!(design.stimulus_editor.pending_field().is_none());
    assert!(design.stimulus_browser.mini(&held).is_none());
    assert_eq!(design.stimulus_browser.scope, StimulusScope::default());
    assert_eq!(
        app.state
            .workbench
            .navigator_trees
            .filter(Workspace::Stimulus),
        ""
    );
}

/// With a cell's symbol in front, its schematic is the workspace's copy, the
/// one the save and the deck read: deleting a stimulus a source there
/// follows gives that source the stimulus's values in that copy, and the
/// drawing shows them when it is in front again.
#[test]
fn deleting_a_stimulus_with_a_symbol_in_front_rewrites_the_saved_drawing() {
    use crate::feature_tests::replay::Replay;
    use crate::workbench::app::project_transactions::open_new_project_dialog;
    use rspice_app_state::state::stimulus_library::fixtures;
    use rspice_app_state::state::{CellViewRef, View, ViewType};

    let mut app = RSpiceApp::test_instance();
    open_new_project_dialog(&mut app.state);
    app.state.project.new_project.name = "untitled".to_owned();
    let params = app.state.project.new_project.params();
    app.state
        .create_new_project_with(&params)
        .expect("the default identity creates a project");
    app.state.project.new_project = Default::default();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    app.state.workbench.activate(Workspace::Design);
    let cell = app.state.model.workspace.content.active_view.clone();
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    app.state.sync_active_schematic_to_workspace();
    let held = stimulus(&app, "bridge_cal_step").expect("fixture");
    app.state
        .model
        .library_manager
        .get_library_mut(&cell.library)
        .and_then(|library| library.get_cell_mut(&cell.cell))
        .expect("the new project's cell")
        .add_view(View::new("symbol", ViewType::Symbol));
    let mut replay = Replay::of(app);
    replay
        .app
        .state
        .open_workspace_view(CellViewRef::new(&cell.library, &cell.cell, "symbol"));
    replay.frames(Vec::new());
    assert_eq!(
        replay.app.state.model.workspace.content.active_view_type(),
        Some(ViewType::Symbol)
    );

    assert_eq!(replay.app.state.model.delete_stimulus(held), Ok(1));
    let saved = replay
        .app
        .state
        .model
        .workspace
        .schematic_editor(&cell.key())
        .and_then(|drawing| {
            drawing
                .document()
                .components
                .iter()
                .find(|component| component.id == id)
                .cloned()
        })
        .expect("V1 in the workspace's copy");
    assert_eq!(saved.follows, None, "the saved V1 holds its own values");
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_export(
        &replay.app.state.model,
    )
    .map(|exported| exported.netlist)
    .unwrap_or_else(|error| panic!("the deck is written: {error}"));
    let card = deck
        .lines()
        .find(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("V1"))
        })
        .unwrap_or_else(|| panic!("no V1 in\n{deck}"));
    assert!(
        card.ends_with("PULSE(-10m 10m 100u 1u 1u 500u 1m)"),
        "{card}"
    );
    assert!(!deck.contains("follows stimulus"), "{deck}");

    replay.app.state.open_workspace_view(cell.clone());
    replay.frames(Vec::new());
    assert_eq!(
        placed(&replay.app, id).follows,
        None,
        "the drawing in front again shows its own values"
    );
}

/// Drop every step but the newest, as the memory the steps may hold runs out.
fn keep_the_newest_step(app: &mut RSpiceApp) {
    let symbols = &mut app.state.design.symbol.history;
    app.state.model.keep_histories_within(symbols, 0);
}

/// The one order has one horizon: when the project's history drops a
/// stimulus's deletion, the older drawing step that made its follower local
/// goes too, so no Undo gives the source back a link to a stimulus that is
/// gone.
#[test]
fn a_drawing_step_older_than_a_dropped_project_step_is_dropped_with_it() {
    use rspice_app_design::workbench::app::actions::stimulus::edit_field;

    let mut app = seeded("bridge_cal_step");
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    let held = stimulus(&app, "bridge_cal_step").expect("fixture");
    app.state.model.make_local_copy(id).expect("local copy");
    app.state.model.delete_stimulus(held).expect("deleted");
    let other = stimulus(&app, "load_step_50u").expect("fixture");
    edit_field(
        other,
        &mut app.state.model,
        &mut app.state.workbench,
        "td",
        "101n",
    );
    keep_the_newest_step(&mut app);
    step(&mut app, Workspace::Stimulus, true);
    step(&mut app, Workspace::Design, true);

    assert_eq!(stimulus(&app, "bridge_cal_step"), None);
    assert_eq!(
        placed(&app, id).follows,
        None,
        "V1 keeps its own values: it follows nothing the project lacks"
    );
}

/// And the other way: a drawing that drops its oldest step takes every
/// project step as old with it.
#[test]
fn a_project_step_older_than_a_dropped_drawing_step_is_dropped_with_it() {
    use rspice_app_design::workbench::app::actions::stimulus::edit_field;

    let mut app = seeded("bridge_cal_step");
    let held = stimulus(&app, "load_step_50u").expect("fixture");
    edit_field(
        held,
        &mut app.state.model,
        &mut app.state.workbench,
        "td",
        "123n",
    );
    assert!(app.state.model.project_undo_sequence().is_some());
    let schematic = &mut app.state.model.schematic;
    schematic.begin_operation("place resistor");
    schematic.add_component(ComponentType::Resistor, Point::new(40, 40));
    assert!(schematic.end_operation());
    keep_the_newest_step(&mut app);
    step(&mut app, Workspace::Design, true);

    assert_eq!(
        app.state.model.project_undo_sequence(),
        None,
        "the field edit is older than the placement the drawing dropped"
    );
}

/// Reverting the stimuli to the saved library drops their changes from the
/// project's history: Undo in Design then takes the drawing's older step
/// instead of stopping at a library step that no longer stands.
#[test]
fn reverting_the_stimuli_leaves_the_drawings_older_steps_to_undo() {
    use crate::workbench::app_state::services_access::revert_document;
    use rspice_app_design::workbench::app::actions::stimulus::edit_field;
    use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
    use rspice_project::registry::ProjectDocumentId;

    let folder = unique_temp_dir("stimulus-revert");
    let mut app = seeded("bridge_cal_step");
    assert!(
        app.state
            .save_project_to_path(&folder.join("bench.rspiceproj")),
        "the project saves"
    );
    let parts = |app: &RSpiceApp| app.state.model.schematic.document().components.len();
    let empty = parts(&app);
    let schematic = &mut app.state.model.schematic;
    schematic.begin_operation("place resistor");
    schematic.add_component(ComponentType::Resistor, Point::new(40, 40));
    assert!(schematic.end_operation());
    let held = stimulus(&app, "load_step_50u").expect("fixture");
    edit_field(
        held,
        &mut app.state.model,
        &mut app.state.workbench,
        "td",
        "123n",
    );

    revert_document(&mut app.state, ProjectDocumentId::StimulusLibrary)
        .expect("the stimuli revert");
    assert!(app.state.model.project_undo_sequence().is_none());
    step(&mut app, Workspace::Design, true);
    assert_eq!(parts(&app), empty, "Undo took the placement");
}

/// Revert keeps the open stimulus open, under the name it was saved with.
/// A stimulus made since the save is not in the saved project, so the
/// nearest row opens instead and the status line names it.
#[test]
fn reverting_the_stimuli_keeps_the_open_one_open_or_says_which_is() {
    use crate::workbench::app_state::services_access::revert_document;
    use rspice_app_design::workbench::app::actions::stimulus::edit_name;
    use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
    use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
    use rspice_project::registry::ProjectDocumentId;

    let folder = unique_temp_dir("stimulus-revert-open");
    let mut app = seeded("load_step_50u");
    assert!(
        app.state
            .save_project_to_path(&folder.join("bench.rspiceproj")),
        "the project saves"
    );
    let open = |app: &RSpiceApp| app.state.design.selected_stimulus_definition.clone();

    edit_name(
        &mut app.state.design.selected_stimulus_definition,
        &mut app.state.model,
        &mut app.state.workbench,
        "load_step_renamed",
    );
    assert_eq!(open(&app).as_deref(), Some("load_step_renamed"));
    revert_document(&mut app.state, ProjectDocumentId::StimulusLibrary)
        .expect("the stimuli revert");
    assert_eq!(open(&app).as_deref(), Some("load_step_50u"));

    let mut library = app.state.model.workspace.content.stimulus_library.clone();
    library
        .insert(
            StimulusDefinition::new("vin_new", ComponentType::VoltageSourcePulse)
                .expect("a stimulus"),
        )
        .expect("the library takes it");
    app.state
        .model
        .publish_stimulus_library(library, Vec::new(), "new stimulus".to_owned())
        .expect("published");
    app.state.design.selected_stimulus_definition = Some("vin_new".to_owned());
    app.state.workbench.prompt = None;
    revert_document(&mut app.state, ProjectDocumentId::StimulusLibrary)
        .expect("the stimuli revert");
    let now = open(&app).expect("a saved stimulus is open");
    assert!(
        stimulus(&app, &now).is_some(),
        "{now} is in the saved project"
    );
    assert_eq!(
        app.state
            .workbench
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.as_str()),
        Some(format!("The saved project has no stimulus 'vin_new', so '{now}' is open.").as_str())
    );
}
