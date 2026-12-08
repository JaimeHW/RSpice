//! Renaming the testbench's cell or its view moves everything that names
//! it: the run starts from the renamed drawing, the test still drives its
//! sources with the stimuli it chooses, and each rename is one step of the
//! project's Undo, walked back and forward in order.

use super::startup::rc;
use super::*;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
use rspice_app_state::state::{CellViewRef, ComponentType, SimulationRunIntent};
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// The deck the open test's run executes, or why the run does not prepare.
fn run_deck(app: &RSpiceApp) -> Result<String, String> {
    SimulationController::build_prepared_snapshot(&app.state, SimulationRunIntent::SimulateRunSet)
        .map(|snapshot| snapshot.executable_netlist().to_owned())
        .map_err(|error| format!("{error:?}"))
}

/// The deck's line for the drive VIN.
fn vin_line(deck: &str) -> Option<String> {
    deck.lines()
        .find(|line| line.to_ascii_uppercase().starts_with("VIN "))
        .map(str::to_owned)
}

/// The RC lowpass, with no configuration used for runs, the open test
/// driving VIN with `vin_chirp`, a 1 kHz sine from the library; with the
/// testbench and VIN's line in the run's deck.
fn rc_with_chosen_chirp() -> (RSpiceApp, CellViewRef, String) {
    let mut app = rc();
    assert!(
        app.state
            .model
            .workspace
            .content
            .configuration_sets
            .active()
            .is_none(),
        "no configuration is used for runs"
    );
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
    let testbench = app.state.model.plan_root_reference();
    let drive = vin_line(&run_deck(&app).expect("the run prepares")).expect("VIN is netlisted");
    assert!(drive.to_ascii_uppercase().contains("SIN("), "{drive}");
    (app, testbench, drive)
}

/// After `step`, everything that names the testbench names `testbench`: the
/// catalog holds it, the run starts from it, the project holds its drawing
/// under that name alone, the test's choice names it, and the run prepares
/// and drives VIN with `drive`.
fn names_the_testbench(app: &RSpiceApp, testbench: &CellViewRef, drive: &str, step: &str) {
    let model = &app.state.model;
    assert!(
        model
            .library_manager
            .get_library(&testbench.library)
            .and_then(|library| library.get_cell(&testbench.cell))
            .and_then(|cell| cell.get_view(&testbench.view))
            .is_some(),
        "after {step}, the catalog holds {}",
        testbench.key()
    );
    assert_eq!(
        &model.plan_root_reference(),
        testbench,
        "after {step}, the run starts from the testbench"
    );
    assert_eq!(
        model
            .workspace
            .content
            .schematic_buffers
            .keys()
            .collect::<Vec<_>>(),
        [&testbench.key()],
        "after {step}, the drawing is held under the testbench's name"
    );
    assert_eq!(
        &model.open_test_choices()[0].source.cell_view,
        testbench,
        "after {step}, the test's choice names the testbench"
    );
    let deck = run_deck(app).unwrap_or_else(|error| panic!("after {step}: {error}"));
    assert_eq!(
        vin_line(&deck).as_deref(),
        Some(drive),
        "after {step}, the test drives VIN with the chirp"
    );
}

/// With no configuration used for runs, the run starts from the project's
/// top cell. Renaming the view it runs moves the run to the new name.
#[test]
fn a_run_follows_a_rename_of_the_testbench_view() {
    let (mut app, testbench, drive) = rc_with_chosen_chirp();

    app.state
        .rename_view(
            &testbench.library,
            &testbench.cell,
            &testbench.view,
            "schematic2",
        )
        .expect("the view is renamed");

    let renamed = CellViewRef::new(&testbench.library, &testbench.cell, "schematic2");
    names_the_testbench(&app, &renamed, &drive, "the view rename");
}

/// Renaming the testbench's cell, and then its view, moves the run, the
/// drawing and the test's choice with each rename.
#[test]
fn a_run_follows_a_rename_of_the_testbench_cell_and_then_of_its_view() {
    let (mut app, testbench, drive) = rc_with_chosen_chirp();

    app.state
        .rename_cell(&testbench.library, &testbench.cell, "rc_bench")
        .expect("the cell is renamed");
    let cell_renamed = CellViewRef::new(&testbench.library, "rc_bench", &testbench.view);
    names_the_testbench(&app, &cell_renamed, &drive, "the cell rename");

    app.state
        .rename_view(&testbench.library, "rc_bench", &testbench.view, "bench")
        .expect("the view is renamed");
    let both_renamed = CellViewRef::new(&testbench.library, "rc_bench", "bench");
    names_the_testbench(&app, &both_renamed, &drive, "the view rename");
}

/// A cell rename and then a view rename are two steps of the project's
/// Undo. The first Undo gives the view its old name, the second the cell;
/// Redo walks the same two steps forward. After each, the testbench is
/// whole under the name it then has.
#[test]
fn undo_walks_a_cell_rename_and_a_view_rename_back_in_order() {
    let (mut app, testbench, drive) = rc_with_chosen_chirp();
    let cell_renamed = CellViewRef::new(&testbench.library, "rc_bench", &testbench.view);
    let both_renamed = CellViewRef::new(&testbench.library, "rc_bench", "bench");
    app.state
        .rename_cell(&testbench.library, &testbench.cell, "rc_bench")
        .expect("the cell is renamed");
    app.state
        .rename_view(&testbench.library, "rc_bench", &testbench.view, "bench")
        .expect("the view is renamed");

    app.state.workbench.workspace = Workspace::Project;
    let steps: [(CommandKey, &CellViewRef, &str); 4] = [
        (ids::UNDO, &cell_renamed, "the first Undo"),
        (ids::UNDO, &testbench, "the second Undo"),
        (ids::REDO, &cell_renamed, "the first Redo"),
        (ids::REDO, &both_renamed, "the second Redo"),
    ];
    for (command, expected, step) in steps {
        assert!(app.command_key_enabled(command), "{step} is offered");
        app.execute_command_key(command);
        let prompt = app
            .state
            .workbench
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.clone());
        for gone in [&testbench, &cell_renamed, &both_renamed] {
            if gone != expected {
                assert!(
                    app.state
                        .model
                        .library_manager
                        .get_library(&gone.library)
                        .and_then(|library| library.get_cell(&gone.cell))
                        .and_then(|cell| cell.get_view(&gone.view))
                        .is_none(),
                    "after {step}, the catalog no longer holds {}: {prompt:?}",
                    gone.key()
                );
            }
        }
        names_the_testbench(&app, expected, &drive, step);
    }
}
