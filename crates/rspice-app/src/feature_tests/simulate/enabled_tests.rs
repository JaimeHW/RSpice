//! Run enabled tests through the whole application: it runs the ticked tests
//! one after another in the tests list's order, skips one that cannot start
//! and says which and why on the status bar, and is refused, with what to
//! change, when no test is ticked or a run already goes.

#![cfg(not(target_arch = "wasm32"))]

use crate::workbench::RSpiceApp;
use crate::workbench::examples::hierarchy_reference;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_simulate::workbench::simulate::enabled_tests::enabled_tests;
use rspice_app_state::product::SimulationPlanId;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

/// The reference project on Simulate > Analyses with three tests: its own,
/// "Nothing on" with every analysis switched off, and "Unticked", which is
/// left out of the enabled tests. Returns them in the list's order.
fn three_tests() -> (RSpiceApp, [SimulationPlanId; 3]) {
    let reference = hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = reference.state;
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Simulate);
    app.state.simulate.simulation_page = SimulationPage::Analyses;
    let model = &mut app.state.model;
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    let nothing_on = model
        .duplicate_test(first, "Nothing on")
        .expect("the test duplicates and opens");
    let plan = model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the copy is open");
    let analyses = plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    for id in analyses.into_iter().rev() {
        plan.set_enabled(id, false)
            .expect("the analysis switches off");
    }
    let unticked = model
        .duplicate_test(first, "Unticked")
        .expect("the test duplicates and opens");
    model
        .set_tests_enabled(&[unticked], false)
        .expect("the test is unticked");
    (app, [first, nothing_on, unticked])
}

/// The ticked tests run one after another, the list's order kept; one that
/// cannot start is skipped, and the status bar names it and says why. The
/// open test stays the one the reader had open.
#[test]
fn run_enabled_tests_runs_the_ticked_tests_and_skips_one_that_cannot_start() {
    let (mut app, [first, nothing_on, unticked]) = three_tests();
    let open = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .unwrap()
        .id();
    assert_eq!(enabled_tests(&app.state.model), vec![first, nothing_on]);
    let key = SimulateCommand::RunEnabledTests.key();
    assert_eq!(
        app.command_availability(key),
        CommandAvailability::Available
    );

    app.execute_command_key(key);

    assert_eq!(
        app.state.prompt_text(),
        Some("Nothing on was skipped: No analysis in this test is switched on."),
        "the status bar names the test and says what to change"
    );
    let run = app
        .state
        .model
        .simulation
        .active_run()
        .expect("the ticked test that can start runs");
    assert_eq!(
        run.prepared_receipt().unwrap().simulation_plan_id(),
        Some(first)
    );
    let membership = run.campaign_membership().expect("one of the enabled tests");
    assert_eq!(
        (membership.member_index(), membership.member_count()),
        (1, 2),
        "the unticked test is not among them"
    );
    assert!(
        app.simulation_controller
            .active_campaign
            .as_ref()
            .is_some_and(|tests| tests.pending.is_empty()),
        "nothing is left to run after it"
    );
    assert_eq!(
        app.state
            .model
            .sim_setup
            .stable_analysis_plan()
            .unwrap()
            .id(),
        open,
        "running the tests opens none of them"
    );
    assert_eq!(open, unticked, "the test made last is the open one");
    assert_eq!(
        app.command_availability(key),
        CommandAvailability::Available,
        "pressed again while they run, the tests wait behind them"
    );

    app.simulation_controller.abort();
}

/// With no test ticked there is nothing to run, and the command says what to
/// change instead of starting nothing.
#[test]
fn run_enabled_tests_is_refused_when_no_test_is_ticked() {
    let (mut app, tests) = three_tests();
    app.state
        .model
        .set_tests_enabled(&tests, false)
        .expect("every test is unticked");

    assert_eq!(
        app.command_availability(SimulateCommand::RunEnabledTests.key()),
        CommandAvailability::Disabled("no test is ticked")
    );
}
