//! Run enabled tests through the whole application: the ticked tests are
//! checked and prepared off the frame, and run one after another in the tests
//! list's order. One that cannot start is skipped, and the status bar says
//! which and why. Asked for while a run goes they wait behind it, and what
//! they need of the machine is asked once, for the largest.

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

/// The frames after the press, until each ticked test has been checked.
fn settle(app: &mut RSpiceApp) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while app.state.runs.preflight.checking_tests.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the tests were not checked"
        );
        rspice_app_runs::workbench::enabled_tests::poll(
            &mut app.state,
            &mut app.simulation_controller,
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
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
        app.state
            .runs
            .preflight
            .checking_tests
            .map(|(_, tests)| tests),
        Some(2),
        "the press only starts the check of the tests"
    );
    assert!(app.state.model.simulation.active_run().is_none());
    assert_eq!(
        app.command_availability(key),
        CommandAvailability::Disabled("the enabled tests are still being checked")
    );
    settle(&mut app);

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

/// The enabled tests asked for while a run goes are checked beside it and
/// wait behind it.
#[test]
fn the_enabled_tests_asked_for_while_a_run_goes_wait_behind_it() {
    let (mut app, _) = three_tests();
    let key = SimulateCommand::RunEnabledTests.key();
    app.execute_command_key(key);
    settle(&mut app);
    let running = app.state.model.simulation.active_run().map(|run| run.id);
    assert!(running.is_some(), "the first press runs its test");

    app.execute_command_key(key);
    settle(&mut app);

    let simulation = &app.state.model.simulation;
    assert_eq!(simulation.active_run().map(|run| run.id), running);
    assert_eq!(
        simulation
            .execution
            .queued_runs
            .iter()
            .map(|run| run.name.as_str())
            .collect::<Vec<_>>(),
        ["Enabled tests"]
    );

    app.simulation_controller.abort();
}

/// Tests that need more memory than is free wait together for one answer,
/// for the largest of them; Stop drops them all, and Run anyway starts them.
#[test]
fn the_enabled_tests_ask_once_for_the_memory_the_largest_needs() {
    use rspice_app_runs::workbench::app_state::run_preflight::HeldRun;
    use rspice_app_workbench::workbench::framework::command_registry::ids;
    use rspice_simulation::execution::run_memory::{
        MachineMemory, forget_machine_memory_here, pretend_machine_memory_here,
    };

    pretend_machine_memory_here(MachineMemory {
        installed_bytes: 16 << 30,
        free_bytes: 0,
    });
    let (mut app, [first, _, unticked]) = three_tests();
    app.state
        .model
        .set_tests_enabled(&[unticked], true)
        .expect("the test is ticked");
    let key = SimulateCommand::RunEnabledTests.key();
    for answer in ["Stop", "Run anyway"] {
        app.execute_command_key(key);
        settle(&mut app);
        let preflight = &app.state.runs.preflight;
        assert!(preflight.held_for_memory.is_some());
        assert_eq!(preflight.held_run, HeldRun::Tests);
        assert!(app.state.model.simulation.active_run().is_none());

        if answer == "Stop" {
            app.execute_command_key(ids::STOP_SIMULATION);
            assert_eq!(
                app.state.prompt_text(),
                Some("Stopped the enabled tests before they ran.")
            );
            assert!(app.state.model.simulation.active_run().is_none());
        } else {
            rspice_app_runs::workbench::preflight::run_held_run_anyway(
                &mut app.state,
                &mut app.simulation_controller,
            )
            .expect("the tests are held");
            let run = app
                .state
                .model
                .simulation
                .active_run()
                .expect("the first test runs");
            assert_eq!(
                run.prepared_receipt().unwrap().simulation_plan_id(),
                Some(first)
            );
        }
        assert!(!app.state.runs.preflight.holds_run());
    }
    forget_machine_memory_here();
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
