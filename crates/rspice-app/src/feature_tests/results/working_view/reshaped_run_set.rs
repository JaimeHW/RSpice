//! A run set that gains an axis between runs solves every point as a new
//! analysis, none of them one the plan's view draws: the view moves onto
//! that run all the same, a pane for each of its analyses, and follows the
//! runs after it, with nothing on the status line.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use crate::workbench::session::project_transactions::create_example_project;
use rspice_app_results::workbench::documents::result_document::create_document::source_analysis_identity;
use rspice_app_results::workbench::documents::result_document::working_view;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::workbench::examples::EXAMPLES;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};
use std::time::{Duration, Instant};

/// The voltage divider example in Design, its run set swept over nothing.
fn divider() -> User {
    let mut app = RSpiceApp::test_instance();
    create_example_project(&mut app.state, EXAMPLES[1]).expect("the example opens as a project");
    let mut user = User::new(app);
    user.app.state.workbench.activate(Workspace::Design);
    for axis in &mut user.app.state.model.sim_setup.run_set.dimensions {
        axis.enabled = false;
    }
    user.settle();
    user
}

/// What the status line says, if anything.
fn status(app: &RSpiceApp) -> Option<String> {
    app.state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
}

/// Whether the plan's view draws each analysis of the shown run from that
/// run.
fn view_reads_the_shown_run(app: &RSpiceApp) -> bool {
    let Some(run) = app.state.model.simulation.active_run() else {
        return false;
    };
    let Some(document) = working_view::view_of_run(app.state.results_reads(), run.dataset_id)
        .and_then(|view| {
            app.state
                .model
                .workspace
                .content
                .visualization_document(view)
        })
    else {
        return false;
    };
    !run.analyses.is_empty()
        && run.analyses.iter().all(|analysis| {
            document
                .pane_of_analysis(source_analysis_identity(run, analysis))
                .and_then(|pane| pane.binding)
                .is_some_and(|binding| binding.dataset.dataset_id == run.dataset_id)
        })
}

/// Run the plan, as Run on the toolbar does, and frame until the run has
/// ended and the view has followed it or the status line says why not.
fn run(user: &mut User) {
    let before = user.app.state.model.simulation.retained.runs.len();
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.wait_for("the run", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before
            && !simulation.execution.has_active_execution()
            && !simulation.execution.trigger_simulation
    });
    // The view follows once the run is digested, away from the frame; a
    // view that never does is the failure the test is for, not a hang.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !view_reads_the_shown_run(&user.app)
        && status(&user.app).is_none()
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
        user.frame(Vec::new());
    }
    user.settle();
}

/// Temperature swept over 0 and 27 °C, then a supply axis added on VCC: the
/// second run's four points share no analysis with the first's two, and the
/// view moves onto it with a pane for each; a third run of the same shape
/// is followed in place.
#[test]
fn a_run_set_that_gains_an_axis_is_followed_by_the_plans_view() {
    let mut user = divider();
    user.app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .push(RunSetDimension::new(
            "temperatures",
            RunSetDimensionKind::Temperature,
            &["0", "27"],
        ));
    user.settle();
    run(&mut user);
    assert_eq!(status(&user.app), None);
    assert!(view_reads_the_shown_run(&user.app));

    let mut supply = RunSetDimension::new("rails", RunSetDimensionKind::Supply, &["4", "5"]);
    supply.target = AxisTarget::Supply {
        sources: vec!["VCC".to_owned()],
    };
    user.app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .push(supply);
    user.settle();
    run(&mut user);
    assert_eq!(
        status(&user.app),
        None,
        "the view moves onto the run of the reshaped run set"
    );
    assert!(view_reads_the_shown_run(&user.app));

    run(&mut user);
    assert_eq!(status(&user.app), None, "and follows the next run");
    assert!(view_reads_the_shown_run(&user.app));
}
