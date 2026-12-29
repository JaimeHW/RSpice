//! The cell a test simulates, seen through a whole application: a rename
//! takes the tests along and Undo gives the name back, a test whose cell is
//! deleted refuses to run and says why, and Check design and the unused
//! cell views follow the tests rather than the project's top cell.

use super::super::design::state_with_populated_user_library;
use crate::workbench::app_state::AppState;
use rspice_app_state::product::SimulationPlanId;
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, Point, SchematicState, View, ViewType,
};
use rspice_app_state::workbench::app_state::design_checks::CheckScope;

fn bench() -> CellViewRef {
    CellViewRef::new("user", "bench", "schematic")
}

/// A project whose top cell places `amp`, with a second drawing `bench`
/// beside it that nothing places, and two tests: the first simulates the
/// project's top cell, the second `bench`. The first is open. Returns the
/// second.
fn two_drawings() -> (AppState, SimulationPlanId) {
    let mut state = state_with_populated_user_library();
    // The project's configuration names the instance it is about `/XAMP`.
    "XAMP".clone_into(&mut state.model.schematic.document_mut_for_test().components[0].name);
    state.sync_active_schematic_to_workspace();
    let model = &mut state.model;
    let mut cell = Cell::new("bench");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    model
        .library_manager
        .get_library_mut("user")
        .expect("the project's library")
        .add_cell(cell);
    let mut drawing = SchematicState::default();
    drawing.add_component(ComponentType::Resistor, Point::new(20, 20));
    model
        .workspace
        .insert_schematic_editor(bench().key(), drawing);
    let first = model
        .sim_setup
        .stable_analysis_plan()
        .expect("a test is open")
        .id();
    let second = model
        .duplicate_test(first, "Bench")
        .expect("the test duplicates and opens");
    model
        .sim_setup
        .set_plan_simulated_cell(second, Some(bench()), "The test simulates bench.")
        .expect("the test takes the cell");
    model.open_test(first).expect("the first test opens");
    (state, second)
}

fn simulated(state: &AppState, test: SimulationPlanId) -> Option<CellViewRef> {
    state
        .model
        .sim_setup
        .design_of_plan(test)
        .expect("the test exists")
        .cell
        .cloned()
}

#[test]
fn a_renamed_cell_takes_the_tests_that_simulate_it_along() {
    let (mut state, second) = two_drawings();
    state
        .rename_cell("user", "bench", "output_stage")
        .expect("the cell renames");
    let renamed = CellViewRef::new("user", "output_stage", "schematic");
    assert_eq!(simulated(&state, second), Some(renamed.clone()));

    state.undo_project_design().expect("the rename undoes");
    assert_eq!(simulated(&state, second), Some(bench()));
    state.redo_project_design().expect("the rename redoes");
    assert_eq!(simulated(&state, second), Some(renamed));
}

#[test]
fn a_test_whose_cell_is_gone_refuses_to_run_and_names_it() {
    let (mut state, second) = two_drawings();
    let model = &mut state.model;
    model.open_test(second).expect("the second test opens");
    model
        .library_manager
        .get_library_mut("user")
        .expect("the project's library")
        .remove_cell("bench");
    model
        .workspace
        .content
        .schematic_buffers
        .remove(&bench().key());
    let said = "This test simulates 'bench', which is no longer in the project. Choose the cell \
                it simulates again.";
    assert_eq!(
        rspice_app_runs::workbench::app_state::run_preflight::simulation_run_block_reason(
            &state.model,
            state.slot_facts()
        )
        .as_deref(),
        Some(said)
    );
    let report = rspice_app_runs::workbench::preflight::collect_report(&state);
    assert!(
        report.blockers.iter().any(|issue| issue.observed == said),
        "{:?}",
        report.blockers
    );
    let netlist =
        rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
            &state.model,
        );
    assert_eq!(
        netlist
            .expect_err("there is nothing to netlist")
            .to_string(),
        said
    );
}

/// Check design walks the drawing the open test simulates, and a drawing any
/// test simulates is a design of its own, not an unused cell view.
#[test]
fn check_design_follows_the_open_test() {
    let (mut state, second) = two_drawings();
    let unused = |state: &AppState, checked: &CellViewRef| {
        state
            .model
            .current_design_check(checked, CheckScope::Design, state.slot_facts())
            .expect("the check describes the design")
            .violations()
            .iter()
            .filter(|violation| {
                violation.violation_type == rspice_design::drc::DrcViolationType::UnusedCellView
            })
            .map(|violation| violation.message.clone())
            .collect::<Vec<_>>()
    };
    let top = CellViewRef::new("user", "top", "schematic");
    state
        .check_design()
        .expect("the first test's design checks");
    assert_eq!(unused(&state, &top), Vec::<String>::new());

    state
        .model
        .open_test(second)
        .expect("the second test opens");
    state
        .check_design()
        .expect("the second test's design checks");
    assert_eq!(unused(&state, &bench()), Vec::<String>::new());
}
