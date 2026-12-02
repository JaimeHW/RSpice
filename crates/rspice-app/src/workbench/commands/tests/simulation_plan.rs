//! Command tests for the simulation plan: the routes onto the plan's own
//! records.
//!
//! A plan owns its analyses, variables, outputs, specifications, run set,
//! model closure, solver options and save policy, and each of those is
//! reachable through a command with a stable identity. A route reachable only
//! by clicking a navigator row cannot be bound to a shortcut or driven from
//! automation.

use super::*;
use crate::workbench::commands::vocabulary::command_registry;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_workbench::workbench::framework::command_registry::CommandFlags;

/// Every Simulation Studio setup route is addressable, the way the Project,
/// Verify and Models pages are. A route reachable only by clicking the
/// navigator tree cannot be bound to a shortcut or driven from automation.
#[test]
fn every_simulation_setup_route_has_one_discoverable_command_with_a_stable_identity() {
    let expected = [
        (SimulationPage::Analyses, "simulation-analyses"),
        (SimulationPage::Excitations, "simulation-excitations"),
        (SimulationPage::Variables, "simulation-variables"),
        (SimulationPage::Outputs, "simulation-outputs"),
        (SimulationPage::RunSet, "simulation-run-set"),
        (SimulationPage::MonteCarlo, "simulation-monte-carlo"),
        (SimulationPage::Optimization, "simulation-optimization"),
        (SimulationPage::Models, "simulation-models"),
        (SimulationPage::ConnectRules, "simulation-connect-rules"),
        (SimulationPage::Solver, "simulation-solver"),
    ];
    assert_eq!(SimulationPage::NAVIGATION.len(), expected.len());

    let registry = command_registry();
    for (page, stable_id) in expected {
        let command = SimulateCommand::Page(page);
        assert!(
            registry.order().contains(&command.key()),
            "setup route is absent from the command registry: {page:?}"
        );
        assert_eq!(command.key().as_str(), stable_id);
        assert_eq!(registry.resolve(stable_id), Some(command.key()));
        assert_eq!(SimulateCommand::from_key(command.key()), Some(command));
        assert!(
            command
                .declared_spec()
                .flags
                .contains(CommandFlags::REQUIRES_OPEN_PROJECT),
            "setup route bypasses the open-project boundary: {page:?}"
        );
    }
}

#[test]
fn simulation_route_commands_activate_the_simulate_workspace_and_exact_route() {
    for page in SimulationPage::NAVIGATION {
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        app.state.workbench.workspace = Workspace::Results;
        app.state.simulate.simulation_page = SimulationPage::Analyses;

        app.execute_command_key(SimulateCommand::Page(page).key());

        assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
        assert_eq!(app.state.simulate.simulation_page, page);
    }
}
