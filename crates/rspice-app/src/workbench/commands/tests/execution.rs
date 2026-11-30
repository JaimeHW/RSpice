//! Commands gated on the executor, and on the verdicts of what it ran.
//!
//! Ownership is the shared invariant. The executor owns the active run, so
//! stopping follows the target's cancellation capability and clearing results
//! cannot remove the run underneath it. A verification route opens its page,
//! and stepping through violations
//! keeps advancing rather than restarting once a jump has changed workspace.

use super::*;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;

#[test]
fn each_verify_command_opens_the_verify_workspace_on_its_view() {
    for page in VerificationPage::NAVIGATION {
        let mut app = RSpiceApp::test_instance();
        app.state.workbench.workspace = Workspace::Project;
        let other = VerificationPage::NAVIGATION
            .into_iter()
            .find(|other| *other != page)
            .expect("more than one view");
        app.state.simulate.verification_page = other;
        let command = SimulateCommand::Verify(page).key();

        assert!(app.command_key_enabled(command), "{page:?}");
        assert_eq!(
            app.command_availability(command),
            CommandAvailability::Available,
            "{page:?}"
        );
        app.execute_command_key(command);

        assert_eq!(app.state.workbench.workspace, Workspace::Verify, "{page:?}");
        assert_eq!(app.state.simulate.verification_page, page);
    }
}

#[test]
fn clear_results_cannot_remove_the_executor_owned_run() {
    let mut app = RSpiceApp::test_instance();
    let run = app.state.model.simulation.start_run();
    run.mark_running().unwrap();
    let identity = run.execution_identity().unwrap();
    app.state.model.simulation.execution.active_execution = Some(identity);
    app.state.model.simulation.execution.is_running = true;

    assert!(!app.command_key_enabled(ResultsCommand::ClearResults.key()));
    assert_eq!(
        app.command_availability(ResultsCommand::ClearResults.key()),
        CommandAvailability::Disabled("an active simulation execution still owns result history")
    );

    app.execute_command_key(ResultsCommand::ClearResults.key());

    assert!(
        app.state
            .model
            .simulation
            .retained
            .run_by_stable_id(identity.run_id)
            .is_some()
    );
}

#[test]
fn stop_command_is_enabled_only_while_an_abort_can_be_requested() {
    let mut app = RSpiceApp::test_instance();
    let stop = SimulateCommand::Stop.key();
    assert!(!app.command_key_enabled(stop));
    let simulation = &mut app.state.model.simulation;
    let identity = simulation
        .start_run()
        .execution_identity()
        .expect("current run has execution identity");
    simulation.execution.active_execution = Some(identity);
    simulation.execution.is_running = false;
    assert!(app.command_key_enabled(stop));

    app.state
        .model
        .simulation
        .request_abort_active_run()
        .unwrap();
    assert!(!app.command_key_enabled(stop));
}

#[test]
fn run_controls_follow_stable_execution_ownership_through_cancellation() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let identity = app
        .state
        .model
        .simulation
        .start_run()
        .execution_identity()
        .expect("current run has execution identity");
    app.state.model.simulation.execution.active_execution = Some(identity);
    app.state.model.simulation.execution.is_running = false;

    // A Run pressed while a run goes waits behind it.
    assert!(app.command_key_enabled(SimulateCommand::Run.key()));
    assert!(app.command_key_enabled(SimulateCommand::Stop.key()));

    app.state
        .model
        .simulation
        .request_abort_active_run()
        .unwrap();
    assert!(app.command_key_enabled(SimulateCommand::Run.key()));
    assert!(!app.command_key_enabled(SimulateCommand::Stop.key()));
    assert_eq!(
        app.command_availability(SimulateCommand::Stop.key()),
        CommandAvailability::Disabled("simulation cancellation is already in progress")
    );
}

#[test]
fn repeated_violation_navigation_keeps_advancing_after_jump_to_design() {
    use rspice_design::drc::{DrcLocation, DrcResult, DrcViolation, DrcViolationType};

    let mut app = RSpiceApp::test_instance();
    let mut result = DrcResult::new();
    for (id, x) in [(1, 10.0), (2, 20.0)] {
        result.add_violation(DrcViolation::new(
            id,
            DrcViolationType::DanglingWire,
            format!("anchored finding {id}"),
            DrcLocation::Point { x, y: 0.0 },
        ));
    }
    result.completed = true;
    // Published through the canonical owner, which is what gives each finding
    // the identity the tour and the Problems grid share.
    app.state
        .publish_active_design_check_result(result)
        .expect("the fixture publishes a current receipt");
    app.state.refresh_active_design_check_projection();
    app.state.workbench.activate(Workspace::Verify);

    let subject = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    let identities = app.state.model.design_rule_finding_identities(&subject);
    assert_eq!(identities.len(), 2, "both findings were published");
    for expected in identities {
        app.execute_command_key(DesignCommand::NextViolation.key());
        assert_eq!(app.state.workbench.workspace, Workspace::Design);
        assert_eq!(
            app.state.model.diagnostics.current_finding(),
            Some(expected),
            "advancing the tour moves the one current finding",
        );
        assert!(
            app.state
                .model
                .schematic
                .session
                .editor
                .center_request
                .is_some()
        );
    }
}
