//! A test's stimulus choices stay true to the project around them: a choice
//! whose source is gone is cleared with one press, a rename of the testbench
//! carries every choice with it, and deleting a chosen stimulus is a change
//! the test's own Undo cannot reach past.

use super::startup::rc;
use super::*;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::stimulus_library::test_choice::SourceDrive;

/// The RC lowpass with `vin_chirp`, a 1 kHz sine, in the library and the
/// open test driving VIN with it; with VIN's component id and the chirp's id.
fn chirping() -> (RSpiceApp, u64, StimulusId) {
    let mut app = rc();
    let mut chirp = StimulusDefinition::new("vin_chirp", ComponentType::VoltageSourceSin, || 42)
        .expect("a stimulus");
    chirp.params = "vo=0 va=1 freq=1k".to_owned();
    let id = chirp.id();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(chirp)
        .expect("the library takes it");
    let vin = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "VIN")
        .expect("the drive")
        .id;
    app.state
        .model
        .choose_test_stimulus(vin, id)
        .expect("the test chooses the chirp");
    (app, vin, id)
}

/// The stimuli the open test chooses, in its order.
fn chosen(app: &RSpiceApp) -> Vec<StimulusId> {
    app.state
        .model
        .open_test_choices()
        .iter()
        .map(|choice| choice.stimulus)
        .collect()
}

/// What the pre-run check says stops the run over the test's stimuli.
fn stimulus_blockers(app: &RSpiceApp) -> Vec<PreflightIssue> {
    collect_report(&app.state)
        .blockers
        .into_iter()
        .filter(|issue| issue.check == "Stimuli")
        .collect()
}

/// A choice whose source was deleted stops the run, and the way out the
/// check names is one press: following the finding clears the choice, the
/// run is no longer stopped, and Undo on Simulate gives the choice back.
#[test]
fn a_choice_whose_source_is_gone_is_cleared_by_one_press_and_undo_gives_it_back() {
    let (mut app, vin, chirp) = chirping();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .retain(|component| component.id != vin);
    app.state.sync_active_schematic_to_workspace();
    let stopped = stimulus_blockers(&app);
    let [stopped] = stopped.as_slice() else {
        panic!("one finding stops the run: {stopped:?}");
    };

    apply_remediation(&mut app, stopped.remediation.clone());
    assert!(chosen(&app).is_empty(), "the press clears the choice");
    assert!(
        stimulus_blockers(&app).is_empty(),
        "nothing about the stimuli stops the run"
    );

    app.state.workbench.workspace = Workspace::Simulate;
    app.execute_command_key(ids::UNDO);
    assert_eq!(chosen(&app), vec![chirp], "Undo gives the choice back");
}

/// Renaming the testbench's cell, or its view, carries the test's choice
/// with it: the renamed test still drives VIN with the chirp, nothing stops
/// its run, its choice still clears and comes back on Simulate, and Undo of
/// the rename puts the choice back on the old name.
#[test]
fn renaming_the_testbench_carries_its_choices() {
    let (mut app, vin, chirp) = chirping();
    let root = app.state.model.plan_root_reference();
    let testbench = |app: &RSpiceApp| {
        app.state.model.open_test_choices()[0]
            .source
            .cell_view
            .clone()
    };
    let reads_chirp = |app: &RSpiceApp| {
        let model = &app.state.model;
        let testbench = model.plan_root_reference();
        let drawn = model
            .workspace
            .schematic_of_root(
                &testbench,
                &model.workspace.content.active_view,
                &model.schematic,
            )
            .expect("the testbench is drawn");
        let source = drawn
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == vin)
            .expect("VIN is drawn")
            .clone();
        matches!(
            model.test_stimuli().drive_of(Some(&testbench), &source),
            SourceDrive::Chosen(stimulus) if stimulus.id() == chirp
        )
    };

    app.state
        .rename_cell(&root.library, &root.cell, "rc_bench")
        .expect("the cell is renamed");
    assert_eq!(chosen(&app), vec![chirp]);
    assert_eq!(testbench(&app).cell, "rc_bench");
    assert!(reads_chirp(&app), "the renamed testbench still drives VIN");
    assert!(stimulus_blockers(&app).is_empty());
    assert_eq!(
        app.state
            .model
            .clear_test_stimulus(vin)
            .map(|_| chosen(&app)),
        Ok(Vec::new()),
        "the renamed choice clears"
    );
    app.state.workbench.workspace = Workspace::Simulate;
    app.execute_command_key(ids::UNDO);
    assert_eq!(chosen(&app), vec![chirp]);
    app.state.workbench.workspace = Workspace::Project;
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        testbench(&app),
        root,
        "Undo of the cell rename puts the choice back on the old cell"
    );

    app.state
        .rename_view(&root.library, &root.cell, &root.view, "bench")
        .expect("the view is renamed");
    assert_eq!(chosen(&app), vec![chirp]);
    assert_eq!(testbench(&app).view, "bench");
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        testbench(&app),
        root,
        "Undo of the view rename puts the choice back on the old view"
    );
}

/// Deleting a stimulus the test chooses moves the test on: the test's own
/// Undo, on Simulate, cannot bring the dead choice back by undoing an
/// earlier edit, and the library's Undo of the delete still gives back the
/// stimulus and the choice together.
#[test]
fn deleting_a_chosen_stimulus_is_a_change_the_tests_undo_cannot_reach_past() {
    let (mut app, _, chirp) = chirping();
    let test = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a test")
        .id();
    app.state
        .model
        .commit_plan_payload(
            test,
            "Variable GAIN added.",
            "Variables",
            |workspace, test| {
                workspace
                    .content
                    .plan_data_mut(test)
                    .ok_or_else(|| "the test's payload".to_owned())?
                    .design_variables
                    .push(
                        rspice_app_state::state::DesignVariable::new(
                            "GAIN".to_owned(),
                            "2".to_owned(),
                            rspice_app_state::state::DesignVariableQuantity::Dimensionless,
                            String::new(),
                            None,
                            true,
                        )
                        .expect("a variable"),
                    );
                Ok(())
            },
        )
        .expect("the variable is added");
    assert_eq!(app.state.model.delete_stimulus(chirp), Ok(0));
    assert!(chosen(&app).is_empty());

    app.state.workbench.workspace = Workspace::Simulate;
    app.execute_command_key(ids::UNDO);
    assert!(
        chosen(&app).is_empty(),
        "the test's Undo does not bring back a choice of a stimulus the project lacks"
    );
    assert!(stimulus_blockers(&app).is_empty());

    app.state.workbench.workspace = Workspace::Stimulus;
    app.execute_command_key(ids::UNDO);
    assert!(
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .get(chirp)
            .is_some(),
        "the library's Undo gives the chirp back"
    );
    assert_eq!(chosen(&app), vec![chirp], "and the test's choice with it");
}
