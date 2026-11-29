//! The Runs tab over the whole application: one row per task of every
//! retained run, read from the store a real run published, and the bar's
//! commands acting on the task the reader selected.

use crate::workbench::RSpiceApp;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_runs::simulation::controller::test_execution::{
    MockExportWorkflowIo, pvt, run_generated_batches,
};
use rspice_app_runs::simulation::controller::test_host::RunTestHost;
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_app_state::state::SimulationRunIntent;
use rspice_app_state::time_compat::Instant;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::docks::console::runs::{
    self, RunsCommand, TaskRow, TaskState,
};
use rspice_app_workbench::workbench::framework::requests::RevealExecutedDeck;
use rspice_app_workbench::workbench::state::ConsoleChannel;
use rspice_app_workbench::workbench::state::workbench_session::{ConsolePage, RunTask};

/// The divider's operating point across two supplies and two temperatures:
/// four tasks.
fn four_corners() -> RunTestHost {
    pvt::run_set_divider(
        AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
        &["-40", "125"],
    )
}

/// An application holding what one run of `host`'s plan published.
fn app_after_run(host: RunTestHost) -> RSpiceApp {
    let host = run_generated_batches(host, 1);
    let mut app = RSpiceApp::test_instance();
    app.state.model = host.model;
    app.state.runs = host.runs;
    app.state.workbench.activate(Workspace::Simulate);
    app
}

fn rows(app: &RSpiceApp) -> Vec<TaskRow> {
    runs::task_rows(&app.state.model)
}

fn select(app: &mut RSpiceApp, task: usize) -> TaskRow {
    let row = rows(app).swap_remove(task);
    app.state.workbench.runs_view.selected = Some(row.task);
    row
}

#[test]
fn every_task_of_a_run_is_a_row_with_its_corner_and_state() {
    let mut app = app_after_run(four_corners());
    let shown = rows(&app);
    assert_eq!(shown.len(), 4, "one row per task: {shown:#?}");
    let corners: Vec<&str> = shown.iter().map(|row| row.corner.as_str()).collect();
    assert_eq!(
        corners,
        [
            "TT, 1.62 V, -40 \u{b0}C",
            "TT, 1.62 V, 125 \u{b0}C",
            "TT, 1.8 V, -40 \u{b0}C",
            "TT, 1.8 V, 125 \u{b0}C",
        ],
        "each row names the point its task solved"
    );
    for (index, row) in shown.iter().enumerate() {
        assert_eq!(row.run, 1);
        assert_eq!(row.task.task, index);
        assert_eq!(row.state, TaskState::Done, "{row:?}");
        assert_eq!(row.analysis, "Operating point");
        assert!(row.message.is_empty(), "a success says nothing: {row:?}");
        assert!(row.result.is_some());
    }
    assert_eq!(runs::failed_task_count(&app.state.model), 0);

    // The engine refused the second point: that row alone is marked, it
    // leads its run, and its message is what the engine said.
    let run = &mut app.state.model.simulation.retained.runs[0];
    let failed = shown[1].result.unwrap();
    run.analyses[failed].success = false;
    run.analyses[failed].error_message =
        Some("Timestep too small at 1.2 ns: raise Max step or loosen RELTOL\nat node out".into());
    let shown = rows(&app);
    let states: Vec<TaskState> = shown.iter().map(|row| row.state).collect();
    assert_eq!(
        states,
        [
            TaskState::Failed,
            TaskState::Done,
            TaskState::Done,
            TaskState::Done
        ]
    );
    assert_eq!(shown[0].task.task, 1);
    assert_eq!(
        shown[0].message,
        "Timestep too small at 1.2 ns: raise Max step or loosen RELTOL"
    );
    assert_eq!(
        runs::failed_task_count(&app.state.model),
        1,
        "the tab counts the failed task"
    );
}

/// The newest run's tasks come first, and the tab counts only the newest
/// run of a test: a test run again without failures clears its count.
#[test]
fn the_newest_run_leads_and_alone_counts_its_failures() {
    let host = run_generated_batches(four_corners(), 2);
    let mut app = RSpiceApp::test_instance();
    app.state.model = host.model;
    app.state.runs = host.runs;
    assert_eq!(
        rows(&app).iter().map(|row| row.run).collect::<Vec<_>>(),
        [2, 2, 2, 2, 1, 1, 1, 1],
        "newest run first"
    );

    app.state.model.simulation.retained.runs[1].analyses[0].success = false;
    assert_eq!(
        runs::failed_task_count(&app.state.model),
        0,
        "the older run's failure was put right by the newer run"
    );
    app.state.model.simulation.retained.runs[0].analyses[0].success = false;
    assert_eq!(runs::failed_task_count(&app.state.model), 1);
}

#[test]
fn a_run_under_way_lists_its_done_running_and_waiting_tasks() {
    let mut host = four_corners();
    host.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    host.sync_active_schematic_to_workspace();
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&host)
        .expect("prepare the complete fixture plan");
    host.model.simulation.execution.trigger_simulation = true;
    controller.update(&mut host, &export_io);
    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    let mut seen = None;
    let ended = |host: &RunTestHost| {
        host.model
            .simulation
            .retained
            .runs
            .first()
            .is_some_and(|run| run.lifecycle.is_terminal())
    };
    while !ended(&host) {
        assert!(Instant::now() < deadline, "fixture batch timed out");
        let done = host
            .model
            .simulation
            .retained
            .runs
            .first()
            .map_or(0, |run| run.analyses.len());
        if seen.is_none() && (1..4).contains(&done) {
            seen = Some((done, runs::task_rows(&host.model)));
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        controller.update(&mut host, &export_io);
    }
    let (done, under_way) = seen.expect("the run was seen between its first and last task");
    // The running task leads, the waiting ones follow it, and the done ones
    // come last, each in the order the run prepared them.
    let states: Vec<TaskState> = under_way.iter().map(|row| row.state).collect();
    assert_eq!(states.len(), 4, "every task is a row before it runs");
    assert!(
        matches!(states[0], TaskState::Running(_)),
        "the running task leads: {states:?}"
    );
    assert_eq!(
        under_way[0].task.task, done,
        "the next task is the running one"
    );
    let waiting = 1..4 - done;
    assert!(
        states[waiting.clone()]
            .iter()
            .all(|state| *state == TaskState::Waiting),
        "{states:?}"
    );
    assert!(
        under_way[waiting]
            .iter()
            .all(|row| row.seconds(f64::MAX).is_none()),
        "a waiting task has taken no time"
    );
    assert!(
        states[4 - done..]
            .iter()
            .all(|state| *state == TaskState::Done),
        "{states:?}"
    );
    let finished = runs::task_rows(&host.model);
    assert!(
        finished.iter().all(|row| row.state == TaskState::Done),
        "{finished:#?}"
    );
}

/// A task still waiting names the corner it will solve at, as the run planned
/// it, and the corner it names is the one it then solves at.
#[test]
fn a_running_run_names_the_corner_of_every_task_still_waiting() {
    let mut host = pvt::run_set_divider(
        AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
        &["-40", "27", "125"],
    );
    host.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    host.sync_active_schematic_to_workspace();
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&host)
        .expect("prepare the complete fixture plan");
    // The run starts its first task; nothing has been polled, so the other
    // five wait.
    controller.start_simulation(&mut host);
    let corners = [
        "TT, 1.62 V, -40 \u{b0}C",
        "TT, 1.62 V, 27 \u{b0}C",
        "TT, 1.62 V, 125 \u{b0}C",
        "TT, 1.8 V, -40 \u{b0}C",
        "TT, 1.8 V, 27 \u{b0}C",
        "TT, 1.8 V, 125 \u{b0}C",
    ];
    let under_way = runs::task_rows(&host.model);
    let shown: Vec<(TaskState, &str)> = under_way
        .iter()
        .map(|row| (row.state, row.corner.as_str()))
        .collect();
    assert!(
        matches!(shown[0].0, TaskState::Running(_)),
        "the first task runs: {shown:?}"
    );
    assert_eq!(shown[0].1, corners[0]);
    assert_eq!(
        shown[1..],
        corners[1..]
            .iter()
            .map(|corner| (TaskState::Waiting, *corner))
            .collect::<Vec<_>>(),
        "each waiting task names its corner"
    );

    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    while !host
        .model
        .simulation
        .retained
        .runs
        .first()
        .is_some_and(|run| run.lifecycle.is_terminal())
    {
        assert!(Instant::now() < deadline, "fixture batch timed out");
        std::thread::sleep(std::time::Duration::from_millis(1));
        controller.update(&mut host, &export_io);
    }
    let finished = runs::task_rows(&host.model);
    assert!(
        finished.iter().all(|row| row.state == TaskState::Done),
        "{finished:#?}"
    );
    assert_eq!(
        finished
            .iter()
            .map(|row| row.corner.as_str())
            .collect::<Vec<_>>(),
        corners,
        "each task solved at the corner it named while it waited"
    );
}

#[test]
fn the_bar_acts_on_the_selected_task() {
    let mut app = app_after_run(four_corners());

    // Nothing selected: each command says so and moves nothing.
    runs::act_on_selected(&mut app, RunsCommand::OpenInResults);
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert!(
        app.state
            .prompt_text()
            .is_some_and(|text| text.contains("Select a task first")),
        "{:?}",
        app.state.prompt_text()
    );

    // A click selects the task and makes its result the one shown.
    let third = select(&mut app, 2);
    runs::show_task(&mut app.state.model, &third);
    let shown_analysis = |app: &RSpiceApp| {
        let simulation = &app.state.model.simulation;
        simulation
            .active_run()
            .zip(simulation.view.active_analysis_idx)
            .map(|(run, index)| (run.id, index))
    };
    assert_eq!(shown_analysis(&app), Some((1, third.result.unwrap())));

    runs::act_on_selected(&mut app, RunsCommand::OpenNetlist);
    let request = app
        .state
        .workbench
        .outbox
        .take::<RevealExecutedDeck>()
        .expect("the selected task's deck is asked for");
    assert_eq!((request.seq, request.point), (1, 2));

    runs::act_on_selected(&mut app, RunsCommand::OpenLog);
    assert!(app.state.workbench.dock_shows(ConsolePage::Console));
    assert_eq!(
        app.state.workbench.console_view.channel,
        ConsoleChannel::Run(1),
        "the log shown is the selected task's run's"
    );

    let second = select(&mut app, 1);
    runs::act_on_selected(&mut app, RunsCommand::OpenInResults);
    app.after_contribution();
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        shown_analysis(&app),
        Some((1, second.result.unwrap())),
        "Results opens on the selected task's analysis"
    );

    // A task whose run has left the history is refused, not opened.
    app.state.workbench.activate(Workspace::Simulate);
    app.state.model.simulation.retained.runs.clear();
    app.state.workbench.runs_view.selected = Some(RunTask {
        run: second.task.run,
        task: 1,
    });
    runs::act_on_selected(&mut app, RunsCommand::OpenInResults);
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert!(
        app.state
            .prompt_text()
            .is_some_and(|text| text.contains("no longer retained")),
        "{:?}",
        app.state.prompt_text()
    );
}

/// The run history window is gone with its manifest export: no route, deep
/// link or command reaches it, and its tasks are the Runs tab's rows.
#[test]
fn the_run_history_window_has_no_route_and_no_command() {
    use rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId;

    assert!(
        SurfaceId::ALL
            .iter()
            .all(|surface| surface.as_str() != "jobs-manager" && surface.label() != "Run history"),
        "no surface is the run history"
    );
    assert!(
        "jobs-manager".parse::<SurfaceId>().is_err(),
        "the old deep link names no surface"
    );
    let registry = crate::workbench::commands::vocabulary::command_registry();
    assert_eq!(registry.resolve("jobs-manager"), None);
    assert!(
        registry
            .ordered()
            .all(|spec| !spec.label.starts_with("Run history") && !spec.label.contains("manifest")),
        "no command opens the window or exports a run manifest"
    );
}
