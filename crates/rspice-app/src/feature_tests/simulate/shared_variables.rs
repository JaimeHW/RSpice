//! Shared variables through the whole application: every test reads them
//! in its deck, a test's own value wins in that test alone, an edit reaches
//! every test's next deck and is one Undo step, the project keeps them, and
//! a run keeps the value it ran with after the shared value changes.

#![cfg(not(target_arch = "wasm32"))]

use crate::workbench::RSpiceApp;
use crate::workbench::examples::hierarchy_reference;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_runs::simulation::controller::test_execution::{
    parameterized_divider, run_generated_batch_in, run_generated_batches,
};
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::product::SimulationPlanId;
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

fn variable(name: &str, value: &str) -> DesignVariable {
    DesignVariable::new(
        name,
        value,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable")
}

/// The reference project, open on Simulate, with a second test copied from
/// the first and the shared variable `wbias` at 4u. Returns the two tests,
/// the copy open.
fn two_tests() -> (RSpiceApp, [SimulationPlanId; 2]) {
    let reference = hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = reference.state;
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Simulate);
    let model = &mut app.state.model;
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    let second = model
        .duplicate_test(first, "Copy")
        .expect("the test duplicates and opens");
    model
        .edit_shared_variables("adding the shared variable wbias", |shared| {
            shared.push(variable("wbias", "4u"));
            Ok(())
        })
        .expect("the shared variable is added");
    (app, [first, second])
}

/// The `.param` card the next deck of the test `id` gives `name`.
fn card(model: &mut Model, id: SimulationPlanId, name: &str) -> Option<String> {
    model.open_test(id).expect("the test opens");
    let deck = SimulationController::prepare_design_netlist_for_inspection(model)
        .unwrap_or_else(|error| panic!("the design netlists: {error}"));
    let prefix = format!(".param {name}=");
    deck.lines()
        .find(|line| line.trim_start().starts_with(&prefix))
        .map(|line| line.trim().to_owned())
}

/// The card a variable `name` at `value` writes.
fn written(name: &str, value: &str) -> Option<String> {
    Some(variable(name, value).netlist_statement())
}

/// Both tests' decks set the shared variable; a test that sets the name
/// itself writes its own value, and the other test still the shared one.
#[test]
fn every_test_reads_a_shared_variable_and_its_own_value_wins_in_it_alone() {
    let (mut app, [first, second]) = two_tests();
    let model = &mut app.state.model;
    assert_eq!(card(model, first, "wbias"), written("wbias", "4u"));
    assert_eq!(card(model, second, "wbias"), written("wbias", "4u"));

    model
        .workspace
        .content
        .add_design_variable(second, variable("wbias", "6u"))
        .expect("the copy takes a value of its own");
    assert_eq!(card(model, second, "wbias"), written("wbias", "6u"));
    assert_eq!(card(model, first, "wbias"), written("wbias", "4u"));
}

/// Editing the shared value changes both tests' next decks, and Undo and
/// Redo take the edit back and make it again, whichever test is open.
#[test]
fn a_shared_edit_reaches_every_tests_next_deck_and_is_one_undo_step() {
    let (mut app, [first, second]) = two_tests();
    let model = &mut app.state.model;
    model
        .edit_shared_variables("editing the shared variable wbias", |shared| {
            shared[0].expression = "8u".to_owned();
            Ok(())
        })
        .expect("the shared variable takes the value");
    assert_eq!(card(model, first, "wbias"), written("wbias", "8u"));
    assert_eq!(card(model, second, "wbias"), written("wbias", "8u"));

    model
        .undo_simulation_setup()
        .expect("a step to undo")
        .expect("the edit is undone");
    assert_eq!(card(model, first, "wbias"), written("wbias", "4u"));
    assert_eq!(card(model, second, "wbias"), written("wbias", "4u"));
    model
        .redo_simulation_setup()
        .expect("a step to redo")
        .expect("the edit is redone");
    assert_eq!(card(model, first, "wbias"), written("wbias", "8u"));
}

/// The shared variables are saved with the project and every test reads
/// them again once it reopens.
#[test]
fn the_project_keeps_its_shared_variables() {
    let root = unique_temp_dir("shared-variables");
    let project = root.join("shared.rspiceproj");
    let (mut app, [first, second]) = two_tests();
    assert!(
        app.state.save_project_to_path(&project),
        "the project saves"
    );

    let mut reopened = RSpiceApp::test_instance();
    assert!(
        reopened.state.load_project_from_path(&project),
        "the project opens"
    );
    let model = &mut reopened.state.model;
    assert_eq!(
        model.sim_setup.shared_variables,
        app.state.model.sim_setup.shared_variables
    );
    assert_eq!(card(model, first, "wbias"), written("wbias", "4u"));
    assert_eq!(card(model, second, "wbias"), written("wbias", "4u"));
    let _ = std::fs::remove_dir_all(root);
}

/// A run records the shared value it ran with, and keeps it after the
/// shared value changes; the next run records the new one.
#[test]
fn a_run_keeps_the_shared_value_it_ran_with() {
    let mut state = parameterized_divider();
    let model = &mut state.model;
    let plan = model.sim_setup.analysis_plan.as_mut().unwrap();
    let draft = AnalysisDraft::for_kind(AnalysisKind::OperatingPoint);
    let (analysis, _) = plan.insert(draft.kind()).unwrap();
    plan.edit(analysis, |target| *target = draft).unwrap();
    let plan = plan.id();
    let r = model
        .workspace
        .content
        .plan_data(plan)
        .unwrap()
        .design_variables[0]
        .id;
    model
        .share_variable(plan, r)
        .expect("the divider's r is shared");

    let ran = |run: &rspice_app_state::state::SimulationRun| {
        run.facts
            .as_ref()
            .expect("the run records what it set")
            .variables
            .iter()
            .find(|setting| setting.name.eq_ignore_ascii_case("r"))
            .map(|setting| setting.value.clone())
    };
    let first = run_generated_batch_in(&mut state, SimulationRunLifecycle::Completed);
    assert_eq!(ran(&first).as_deref(), Some("1k"));

    state
        .model
        .edit_shared_variables("editing the shared variable r", |shared| {
            shared[0].expression = "3k".to_owned();
            Ok(())
        })
        .expect("the shared variable takes the value");
    let kept = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.id == first.id)
        .expect("the first run is kept");
    assert_eq!(ran(kept).as_deref(), Some("1k"));
    let state = run_generated_batches(state, 1);
    let next = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.id != first.id)
        .expect("the second run is kept");
    assert_eq!(ran(next).as_deref(), Some("3k"));
}
