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
