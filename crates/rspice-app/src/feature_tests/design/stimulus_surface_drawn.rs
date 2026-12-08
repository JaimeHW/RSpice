//! The stimulus surface drawn through a whole application.

use super::stimulus_surface::seeded;
use rspice_app_design::workbench::surfaces::stimulus::tests::follower;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::stimulus_library::definition::StimulusFamily;

#[test]
fn a_family_switch_resets_the_shape_parameters_and_undo_restores_them() {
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
    assert_eq!(draft.working().params, "");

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
    let sources = placed_sources(&app.state.model.schematic, library, None);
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
