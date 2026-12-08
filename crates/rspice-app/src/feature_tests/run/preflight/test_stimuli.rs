//! Each test drives the sources on its testbench with the stimuli it
//! chooses: two tests of one drawing write different lines for the same
//! source, the run's deck and the exported deck alike, and the drawing never
//! changes.

use super::startup::rc;
use super::*;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_state::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use rspice_app_state::state::{ComponentType, SimulationRunIntent};

/// The RC lowpass, its drive drawn as a 1 V DC source, with `vin_chirp`, a
/// 1 kHz sine, in the library; with the drive's component id and the
/// chirp's id.
fn rc_with_chirp() -> (RSpiceApp, u64, StimulusId) {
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
    let drive = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "VIN")
        .expect("the drive")
        .id;
    (app, drive, id)
}

/// The deck the open test's run executes.
fn run_deck(app: &RSpiceApp) -> String {
    SimulationController::build_prepared_snapshot(&app.state, SimulationRunIntent::SimulateRunSet)
        .expect("the run prepares")
        .executable_netlist()
        .to_owned()
}

/// The deck File ▸ Export ▸ Netlist writes for the open test.
fn exported_deck(app: &RSpiceApp) -> String {
    rspice_app_code::workbench::menu_bar::netlist_export::build_menu_netlist_in(
        &app.state.model,
        app.state.workbench.messages(),
    )
    .expect("the deck exports")
    .source
}

/// The drive's line, and the comment saying what drives it.
fn drive_lines(deck: &str) -> Vec<String> {
    deck.lines()
        .filter(|line| {
            let upper = line.to_ascii_uppercase();
            upper.starts_with("VIN ") || upper.starts_with("* VIN ")
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn two_tests_of_one_testbench_drive_the_same_source_differently() {
    let (mut app, vin, chirp) = rc_with_chirp();
    let drawn = drive_lines(&run_deck(&app));
    assert!(
        drawn
            .iter()
            .all(|line| !line.to_ascii_uppercase().contains("SIN(")),
        "{drawn:?}"
    );

    let chirping = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a test is open")
        .id();
    app.state
        .model
        .choose_test_stimulus(vin, chirp)
        .expect("the test chooses the chirp");
    let chosen = drive_lines(&run_deck(&app));
    assert!(
        chosen
            .iter()
            .any(|line| line.starts_with("VIN ") && line.to_ascii_uppercase().contains("SIN(")),
        "{chosen:?}"
    );
    assert!(
        chosen.contains(&"* VIN is driven by stimulus vin_chirp, this test's choice".to_owned()),
        "{chosen:?}"
    );
    assert_eq!(drive_lines(&exported_deck(&app)), chosen);
    assert_eq!(
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == vin)
            .map(|component| (component.kind, component.follows)),
        Some((ComponentType::VoltageSource, None)),
        "the drawing is left as drawn"
    );

    // A copy of the test carries its choice; dropped there, the copy drives
    // the source as drawn while the first test still drives the chirp.
    app.state
        .model
        .duplicate_test(chirping, "As drawn")
        .expect("the test duplicates");
    assert_eq!(drive_lines(&run_deck(&app)), chosen, "the copy's choice");
    app.state
        .model
        .clear_test_stimulus(vin)
        .expect("the copy drives VIN as drawn");
    assert_eq!(drive_lines(&run_deck(&app)), drawn);
    assert_eq!(drive_lines(&exported_deck(&app)), drawn);

    app.state
        .model
        .open_test(chirping)
        .expect("the first test opens");
    assert_eq!(drive_lines(&run_deck(&app)), chosen);
}

/// The pre-run check lists the source the test drives otherwise than drawn,
/// and stops the run, naming the test, the source and the stimulus, once
/// that stimulus is gone.
#[test]
fn the_pre_run_check_names_a_chosen_stimulus_and_stops_for_a_missing_one() {
    let (mut app, vin, chirp) = rc_with_chirp();
    app.state
        .model
        .choose_test_stimulus(vin, chirp)
        .expect("the test chooses the chirp");
    let test = app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned();
    let report = collect_report(&app.state);
    assert!(
        report.advisories.iter().any(|note| note.message
            == format!("Test '{test}' drives VIN with vin_chirp instead of as drawn.")
            && note.remediation == Some(PreflightRemediation::TestStimuli)),
        "{:?}",
        report.advisories
    );
    assert!(
        report.blockers.iter().all(|issue| issue.check != "Stimuli"),
        "{:?}",
        report.blockers
    );

    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .delete(chirp)
        .expect("the chirp is deleted behind the test's back");
    let report = collect_report(&app.state);
    let stopped = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Stimuli")
        .expect("the missing stimulus stops the run");
    assert_eq!(
        stopped.observed,
        format!(
            "Test '{test}' drives VIN with stimulus 'vin_chirp', which the project no longer has."
        )
    );
    assert_eq!(stopped.remediation, PreflightRemediation::TestStimuli);
}

/// Deleting a stimulus a test chooses asks first, naming the test and the
/// source; the delete drops the choice in the same step, and one Undo gives
/// back the stimulus and the choice together.
#[test]
fn deleting_a_chosen_stimulus_names_the_test_and_undo_gives_back_its_choice() {
    use rspice_app_design::workbench::app::actions::stimulus::{DELETE_CHOSEN, delete_question};
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let (mut app, vin, chirp) = rc_with_chirp();
    app.state
        .model
        .choose_test_stimulus(vin, chirp)
        .expect("the test chooses the chirp");
    let test = app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned();
    let question = delete_question(&app.state.model, chirp).expect("the delete asks first");
    assert_eq!(
        question.tests,
        vec![format!("Test '{test}' drives VIN with it.")]
    );
    assert_eq!(
        question.consequence,
        "1 test chooses it. After the delete, that test drives its sources as drawn."
    );
    assert_eq!(question.answer, DELETE_CHOSEN);

    assert_eq!(app.state.model.delete_stimulus(chirp), Ok(0));
    assert!(app.state.model.open_test_choices().is_empty());
    assert!(
        collect_report(&app.state)
            .blockers
            .iter()
            .all(|issue| issue.check != "Stimuli"),
        "the test drives VIN as drawn"
    );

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
        "the chirp is back"
    );
    assert_eq!(
        app.state
            .model
            .open_test_choices()
            .iter()
            .map(|choice| choice.stimulus)
            .collect::<Vec<_>>(),
        vec![chirp],
        "and so is the test's choice"
    );
}
