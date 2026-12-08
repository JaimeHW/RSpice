//! The stimulus surface drawn through a whole application.

use super::stimulus_surface::seeded;
use rspice_app_design::workbench::surfaces::stimulus::tests::follower;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::stimulus_library::definition::StimulusFamily;

/// A type change keeps the fields both shapes share, as a source's Function
/// row does: a pulse's delay is a sine's delay. Every other field of the
/// old shape goes.
#[test]
fn a_family_switch_keeps_only_the_shared_fields_and_undo_restores_them() {
    let mut app = seeded("bridge_cal_step");
    let before = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("bridge_cal_step")
        .expect("fixture")
        .params
        .clone();

    rspice_app_design::workbench::app::actions::stimulus::edit_family(
        app.state.design.selected_stimulus_definition.as_deref(),
        &mut app.state.design.stimulus_editor,
        &app.state.model,
        StimulusFamily::Sin,
    );
    let draft = app
        .state
        .design
        .stimulus_editor
        .draft("bridge_cal_step")
        .expect("draft");
    assert_eq!(
        draft.working().component_type(),
        ComponentType::VoltageSourceSin
    );
    assert_eq!(draft.working().params, "td=100u");

    assert!(
        rspice_app_design::workbench::app::actions::stimulus::undo_draft(
            app.state.design.selected_stimulus_definition.as_deref(),
            &mut app.state.design.stimulus_editor,
            &app.state.model,
        )
    );
    let draft = app
        .state
        .design
        .stimulus_editor
        .draft("bridge_cal_step")
        .expect("draft");
    assert_eq!(draft.working().params, before);
    assert!(!draft.is_dirty());
}

/// Renaming a stimulus changes nothing in the sources that follow it: they
/// follow its id, so the line they write is the line they wrote, and every
/// surface names the stimulus by the name it has now. Nothing reaches into the
/// design to make that true, which keeps a follower on an unloaded sheet as
/// safe as the one on this one.
#[test]
fn renaming_a_stimulus_changes_nothing_in_the_sources_that_follow_it() {
    use rspice_app_state::simulation::placed_sources::{Following, placed_sources};
    use rspice_app_state::simulation::stimulus_realize::stated_card_text;

    let mut app = seeded("bridge_cal_step");
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    let stimulus = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("bridge_cal_step")
        .expect("fixture")
        .id();
    let component = |app: &crate::workbench::RSpiceApp| {
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .cloned()
            .expect("the follower")
    };
    let before = component(&app);
    let line = |app: &crate::workbench::RSpiceApp| {
        stated_card_text(
            &component(app),
            ["a", "b"],
            &app.state.model.workspace.content.stimulus_library,
        )
    };
    let line_before = line(&app);

    rspice_app_design::workbench::app::actions::stimulus::edit_name(
        app.state.design.selected_stimulus_definition.as_deref(),
        &mut app.state.design.stimulus_editor,
        &app.state.model,
        "bridge_cal_pulse",
    );
    rspice_app_design::workbench::app::actions::stimulus::apply_draft(
        &mut app.state.design.selected_stimulus_definition,
        &mut app.state.design.stimulus_editor,
        &mut app.state.model,
        &mut app.state.workbench,
    );

    let library = &app.state.model.workspace.content.stimulus_library;
    assert_eq!(
        library
            .definitions()
            .iter()
            .filter(|definition| definition.name().starts_with("bridge_cal"))
            .count(),
        1,
        "a rename moves one record rather than leaving two"
    );
    assert!(
        library.by_name("bridge_cal_step").is_none(),
        "the old name answers for nothing"
    );
    assert_eq!(
        library.by_name("bridge_cal_pulse").map(|held| held.id()),
        Some(stimulus)
    );
    assert_eq!(component(&app), before, "the follower is not touched");
    assert_eq!(
        line(&app),
        line_before,
        "the line it writes does not change"
    );
    let sources = placed_sources(&app.state.model.schematic, library, None, None);
    let source = sources
        .iter()
        .find(|source| source.component_id == id)
        .expect("placed");
    assert_eq!(
        source.follows,
        Following::Stimulus {
            id: stimulus,
            name: "bridge_cal_pulse".to_owned()
        }
    );
}

/// The follower `id`, as the drawing holds it.
fn placed(app: &crate::workbench::RSpiceApp, id: u64) -> rspice_app_state::state::Component {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .cloned()
        .expect("the follower")
}

/// An edit of what a follower drives, made where the follower is shown as it
/// drives (the inspector), leaves a local copy holding the stimulus's values
/// with the edit, in one undo step, and the status line says so. An edit of
/// what the source is keeps it following.
#[test]
fn an_edit_of_a_followers_drive_makes_it_a_local_copy_in_one_step() {
    use rspice_app_state::state::{format_params_string, parse_params_string};

    let mut app = seeded("bridge_cal_step");
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    let stimulus = placed(&app, id).follows.expect("it follows");
    let shown = |app: &crate::workbench::RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .driven(&placed(app, id))
            .into_owned()
    };
    let edited = |shown: &rspice_app_state::state::Component, field: &str, value: &str| {
        let mut params = parse_params_string(&shown.params);
        params.insert(field.to_owned(), value.to_owned());
        let mut candidate = shown.clone();
        candidate.params = format_params_string(&params);
        candidate
    };

    let before = shown(&app);
    let (committed, said) = app
        .state
        .model
        .edit_shown_component(&before, edited(&before, "rs", "5"), "Edit rs")
        .expect("an edit of the source's own field commits");
    assert!(committed);
    assert_eq!(said, None);
    assert_eq!(placed(&app, id).follows, Some(stimulus), "it still follows");

    let before = shown(&app);
    let (committed, said) = app
        .state
        .model
        .edit_shown_component(&before, edited(&before, "td", "7u"), "Edit td")
        .expect("an edit of the drive commits");
    assert!(committed);
    assert_eq!(
        said.as_deref(),
        Some("V1 no longer follows bridge_cal_step: it holds its own values now.")
    );
    let local = placed(&app, id);
    assert_eq!(local.follows, None);
    let mut expected = parse_params_string(&before.params);
    expected.insert("td".to_owned(), "7u".to_owned());
    assert_eq!(parse_params_string(&local.params), expected);
    assert_eq!(local.value, before.value);

    assert!(app.state.model.schematic.undo(), "one step undoes it");
    assert_eq!(placed(&app, id).follows, Some(stimulus));
    assert_eq!(shown(&app), before);
}

/// Changing a stimulus's type in the library draws every source following
/// it as the new type, so the symbol is never another type's.
#[test]
fn a_stimulus_type_change_draws_its_followers_as_the_new_type() {
    let mut app = seeded("bridge_cal_step");
    let id = follower(&mut app.state.model, "bridge_cal_step", "V1");
    assert_eq!(placed(&app, id).kind, ComponentType::VoltageSourcePulse);

    rspice_app_design::workbench::app::actions::stimulus::edit_family(
        app.state.design.selected_stimulus_definition.as_deref(),
        &mut app.state.design.stimulus_editor,
        &app.state.model,
        StimulusFamily::Sin,
    );
    rspice_app_design::workbench::app::actions::stimulus::apply_draft(
        &mut app.state.design.selected_stimulus_definition,
        &mut app.state.design.stimulus_editor,
        &mut app.state.model,
        &mut app.state.workbench,
    );

    assert_eq!(placed(&app, id).kind, ComponentType::VoltageSourceSin);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .driven(&placed(&app, id))
            .kind,
        ComponentType::VoltageSourceSin
    );
}
