//! A run keeps the setup it ran, through the real run path and the real
//! store: written as it starts, kept when some of its tasks run again in it,
//! and saved and read back with the project's results.

use super::subset_run_tests::{
    ask, fail_once, run_the_sweep, set_variable, settle, sweep, the_run,
};
use crate::state::SimulationState;
use rspice_simulation_contract::run_setup::TestSetup;
use rspice_simulation_contract::setup_compare::differ;

/// The open test's setup as it stands now.
fn now(state: &crate::simulation::controller::test_host::RunTestHost) -> TestSetup {
    let model = &state.model;
    TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        model.sim_setup.stable_analysis_plan().expect("a test").id(),
    )
    .expect("the open test exports")
}

fn variable_expression(setup: &TestSetup, name: &str) -> Option<String> {
    setup
        .payload
        .design_variables
        .iter()
        .find(|variable| variable.name == name)
        .map(|variable| variable.expression.clone())
}

/// The results as a project saves them, read back as a reopened project
/// reads them.
fn saved_and_reopened(simulation: &SimulationState) -> SimulationState {
    let persisted = crate::io::capture_simulation_results(simulation);
    let json = serde_json::to_string(&persisted).expect("the results save");
    let decoded = serde_json::from_str(&json).expect("the saved results read");
    crate::io::simulation_state_from_results(decoded).expect("the results reopen")
}

#[test]
fn a_run_keeps_the_setup_it_ran_through_a_save_and_a_reopen() {
    let mut state = sweep(&["2k", "3k"]);
    let _controller = run_the_sweep(&mut state);
    let kept = the_run(&state)
        .setup
        .clone()
        .expect("a test's run keeps the setup it ran");
    let ran = TestSetup::read(&kept).expect("the setup reads back");
    assert_eq!(
        kept.test,
        state.model.sim_setup.stable_analysis_plan().unwrap().id()
    );
    assert!(
        kept.design.is_some(),
        "the design it ran is named by its digest"
    );
    assert_eq!(
        kept.variable("k").map(f64::to_bits),
        Some(1_000.0_f64.to_bits()),
        "a variable keeps the number the run's deck gave it"
    );
    assert_eq!(variable_expression(&ran, "r").as_deref(), Some("2k"));
    assert!(
        !differ(&ran, &now(&state)),
        "the setup kept is the setup the test held"
    );

    let reopened = saved_and_reopened(&state.model.simulation);
    assert_eq!(reopened.retained.runs[0].setup.as_ref(), Some(&kept));

    let run = the_run(&state).run_id;
    assert_eq!(
        state.model.design_changed_since(run),
        Some(false),
        "the design stands as the run ran it"
    );
    if let Some(setup) = state.model.simulation.retained.runs[0].setup.as_mut() {
        setup.design = Some(crate::product::ContentDigest::from_bytes([7; 32]));
    }
    assert_eq!(state.model.design_changed_since(run), Some(true));
}

#[test]
fn tasks_run_again_in_their_run_keep_the_setup_it_ran() {
    let mut state = sweep(&["2k", "3k", "4k"]);
    let mut controller = run_the_sweep(&mut state);
    let kept = the_run(&state).setup.clone().expect("a kept setup");
    let failed = fail_once(&mut state, 1);

    ask(&mut state, vec![failed], "1 failed point");
    settle(&mut controller, &mut state);

    assert_eq!(state.model.simulation.retained.runs.len(), 1);
    let run = the_run(&state);
    assert_eq!(run.reruns.len(), 1, "the failed point ran again in its run");
    assert_eq!(run.setup.as_ref(), Some(&kept));
}

#[test]
fn tasks_run_again_after_an_edit_make_a_run_that_keeps_the_setup_they_ran() {
    let mut state = sweep(&["2k", "3k", "4k"]);
    let mut controller = run_the_sweep(&mut state);
    let kept = the_run(&state).setup.clone().expect("a kept setup");
    let failed = fail_once(&mut state, 1);
    set_variable(&mut state, "k", "2k");

    ask(&mut state, vec![failed], "1 failed point");
    settle(&mut controller, &mut state);

    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 2, "{}", state.model.simulation.execution.status);
    let source = runs
        .iter()
        .find(|run| run.reruns.is_empty() && run.setup.as_ref() == Some(&kept));
    assert!(source.is_some(), "the run it came from keeps its own setup");
    let again = runs
        .iter()
        .find(|run| run.setup.as_ref() != Some(&kept))
        .and_then(|run| run.setup.as_ref())
        .expect("the run of the tasks alone keeps a setup");
    let again = TestSetup::read(again).expect("its setup reads back");
    assert_eq!(variable_expression(&again, "k").as_deref(), Some("2k"));
    assert!(!differ(&again, &now(&state)));
}
