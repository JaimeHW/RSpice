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
use rspice_app_state::state::{SimulationRunIntent, SimulationRunLifecycle};
use rspice_app_state::time_compat::Instant;
use rspice_app_state::workbench::preferences::ScalarPreference;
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

/// Solve at most `simultaneous` of a run's tasks at once.
fn solve_at_once(host: &mut RunTestHost, simultaneous: u32) {
    host.model
        .preferences
        .set_scalar(ScalarPreference::SimultaneousTasks, simultaneous)
        .expect("the count is one the preference holds");
}

/// Six long tasks, none needing another.
const LONG: &str = "* six long tasks\n\
    V1 in 0 DC 0 SIN(0 1 1k)\n\
    R1 in out 1k\n\
    C1 out 0 100n\n\
    R2 out 0 1k\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .end\n";

/// A host holding `deck`, solving at most `simultaneous` of its tasks at
/// once.
fn deck_host(deck: &str, simultaneous: u32) -> RunTestHost {
    let mut host = RunTestHost::default();
    solve_at_once(&mut host, simultaneous);
    host.model.simulation.execution.run_intent = SimulationRunIntent::ManualDeck;
    host.model
        .simulation
        .source
        .netlist_content
        .set(deck.to_owned());
    host
}

/// A deck's run is listed by its deck's file, as a test's is by its test, so
/// the runs of two decks read apart wherever runs are named.
#[test]
fn a_decks_run_goes_by_its_deck() {
    let folder = std::env::temp_dir().join(format!("rspice-deck-run-name-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a scratch directory");
    let deck = "* bias\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n";
    let path = folder.join("amp_tb.cir");
    std::fs::write(&path, deck).expect("write the deck");
    let run = rspice_app_runs::simulation::controller::test_execution::run_manual_batch_at(
        deck,
        &path,
        SimulationRunLifecycle::Completed,
    );
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(run.name(), format!("Run {} \u{b7} amp_tb.cir", run.id));
    let mut host = RunTestHost::default();
    host.model.simulation.retained.runs.push(run);
    let rows = runs::task_rows(&host.model);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].test, "amp_tb.cir");
    assert_eq!(rows[0].run_name, "amp_tb.cir");
}

/// Press Run on the deck `host` holds, as the Run button does.
fn press_run(host: &mut RunTestHost, controller: &mut SimulationController) {
    controller
        .prepare_deck_run(&*host)
        .expect("the fixture deck prepares");
    host.model.simulation.execution.trigger_simulation = true;
}

/// Drive frames until `done` says so.
fn frames_until(
    host: &mut RunTestHost,
    controller: &mut SimulationController,
    mut done: impl FnMut(&RunTestHost, &SimulationController) -> bool,
) {
    let export_io = MockExportWorkflowIo::default();
    let deadline = Instant::now() + std::time::Duration::from_secs(180);
    loop {
        controller.update(host, &export_io);
        if done(host, controller) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the run timed out: {}",
            host.model.simulation.execution.status
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The tasks solving as the last frame ended, as the run records them.
fn solving(host: &RunTestHost) -> usize {
    host.model
        .simulation
        .execution
        .started_tasks
        .iter()
        .filter(|task| task.finished.is_none())
        .count()
}

/// Whether the newest run has ended and nothing it started still solves.
fn ended(host: &RunTestHost, controller: &SimulationController) -> bool {
    host.model
        .simulation
        .retained
        .runs
        .first()
        .is_some_and(|run| run.lifecycle.is_terminal())
        && !controller.is_running()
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
            "1.62 V, -40 \u{b0}C",
            "1.62 V, 125 \u{b0}C",
            "1.8 V, -40 \u{b0}C",
            "1.8 V, 125 \u{b0}C",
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

/// A failed task reads as the engine's sentence on the Runs tab and the
/// Problems page; the run's log keeps the account, the same words after the
/// analysis's name, and neither carries the label of the engine's category
/// ("Circuit error: "). An AC mismatch of
/// a design with no statistics and a stability analysis whose probe is no
/// source both fail in the engine, each through its own service.
#[test]
fn a_failed_task_reads_as_the_engines_sentence_and_its_log_keeps_the_account() {
    use rspice_app_state::diagnostics::LogSeverity;
    use rspice_app_state::workbench::app_state::diagnostic_store::listing;

    let mut host = pvt::divider();
    let plan = host.model.sim_setup.analysis_plan.as_mut().unwrap();
    plan.insert(AnalysisKind::AcMismatch).unwrap();
    let (stability, _) = plan.insert(AnalysisKind::Stb).unwrap();
    plan.edit(stability, |draft| {
        if let AnalysisDraft::Stb(setup) = draft {
            setup.probe_source = "VNOPE".to_owned();
        }
    })
    .unwrap();
    let app = app_after_run(host);

    let sentences = [
        (
            "AC mismatch",
            ".ACMATCH needs a `statistics { mismatch { vary ... } }` block; none is bound to \
             this design. Attach a Spectre model library whose bound section declares one, or \
             include a Spectre file that does.",
        ),
        (
            "Stability",
            "STB probe 'VNOPE' is not a voltage source in the circuit; insert a 0 V source in \
             the loop and name it as the probe.",
        ),
    ];
    let mut failed: Vec<(String, String)> = rows(&app)
        .into_iter()
        .filter(|row| row.state == TaskState::Failed)
        .map(|row| (row.analysis, row.message))
        .collect();
    failed.sort();
    assert_eq!(
        failed,
        sentences.map(|(analysis, sentence)| (analysis.to_owned(), sentence.to_owned())),
        "each failed task reads as the engine's sentence"
    );

    let listed = listing::listing(&app.state);
    let mut problems: Vec<&str> = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .filter(|row| row.code == "RUN-FAILED")
        .map(|row| row.message)
        .collect();
    problems.sort_unstable();
    assert_eq!(
        problems,
        sentences.map(|(_, sentence)| sentence),
        "the Problems page states each failure as the Runs tab does"
    );

    let run = &app.state.model.simulation.retained.runs[0];
    for (analysis, sentence) in sentences {
        let account = run
            .log
            .lines()
            .iter()
            .find(|line| {
                line.severity == LogSeverity::Error
                    && line.message.starts_with(&format!("{analysis} failed: "))
            })
            .map(|line| line.message.as_str())
            .unwrap_or_else(|| panic!("{analysis} is in its run's log: {:?}", run.log.lines()));
        assert!(
            account.contains(sentence.trim_end_matches('.')) && !account.contains(" error: "),
            "the log keeps the account of {analysis}, without a category label: {account}"
        );
    }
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

/// One task at a time: the task solving leads, from when it started, the
/// waiting ones follow it with no time taken, and the done ones come last,
/// each in the order the run prepared them.
#[test]
fn a_run_under_way_lists_its_done_running_and_waiting_tasks() {
    const TASKS: usize = 6;
    let mut host = deck_host(LONG, 1);
    let mut controller = SimulationController::new();
    press_run(&mut host, &mut controller);
    let kept = |host: &RunTestHost| {
        host.model
            .simulation
            .retained
            .runs
            .first()
            .map_or(0, |run| {
                run.analyses
                    .iter()
                    .filter(|result| !result.is_live_partial())
                    .count()
            })
    };
    let mut seen = None;
    frames_until(&mut host, &mut controller, |host, _| {
        let done = kept(host);
        if seen.is_none() && (1..TASKS).contains(&done) && solving(host) == 1 {
            seen = Some((done, runs::task_rows(&host.model)));
        }
        host.model
            .simulation
            .retained
            .runs
            .first()
            .is_some_and(|run| run.lifecycle.is_terminal())
    });
    let (done, under_way) = seen.expect("the run was seen solving between its first and last task");
    let states: Vec<TaskState> = under_way.iter().map(|row| row.state).collect();
    assert_eq!(states.len(), TASKS, "every task is a row before it runs");
    assert!(
        matches!(states[0], TaskState::Running(_)),
        "the task solving leads: {states:?}"
    );
    assert_eq!(
        under_way[0].task.task, done,
        "the next task is the one solving"
    );
    assert!(under_way[0].started.is_some() && under_way[0].ended.is_none());
    let waiting = 1..TASKS - done;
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
    for row in &under_way[TASKS - done..] {
        assert_eq!(row.state, TaskState::Done, "{states:?}");
        assert!(
            row.seconds(f64::MAX).is_some(),
            "a done task took the time its run recorded: {row:?}"
        );
    }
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
    // One task at a time: the first frame starts the first point, and the
    // other five wait.
    solve_at_once(&mut host, 1);
    host.model.simulation.execution.trigger_simulation = true;
    controller.update(&mut host, &export_io);
    let corners = [
        "1.62 V, -40 \u{b0}C",
        "1.62 V, 27 \u{b0}C",
        "1.62 V, 125 \u{b0}C",
        "1.8 V, -40 \u{b0}C",
        "1.8 V, 27 \u{b0}C",
        "1.8 V, 125 \u{b0}C",
    ];
    let under_way = runs::task_rows(&host.model);
    let first = under_way
        .iter()
        .find(|row| row.task.task == 0)
        .expect("the first task is a row");
    assert!(
        matches!(first.state, TaskState::Running(_) | TaskState::Done),
        "the first task has started: {under_way:#?}"
    );
    assert_eq!(first.corner, corners[0]);
    let mut waiting: Vec<(usize, &str)> = under_way
        .iter()
        .filter(|row| row.state == TaskState::Waiting)
        .map(|row| (row.task.task, row.corner.as_str()))
        .collect();
    waiting.sort_unstable();
    assert_eq!(
        waiting,
        (1..6).map(|task| (task, corners[task])).collect::<Vec<_>>(),
        "each waiting task names its corner"
    );

    frames_until(&mut host, &mut controller, |host, _| {
        host.model
            .simulation
            .retained
            .runs
            .first()
            .is_some_and(|run| run.lifecycle.is_terminal())
    });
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

/// Tasks solving together each read Running from when each started. Stop
/// turns every one of them to Stopping at once, each keeping its share; once
/// the run has ended they read Stopped, and the tasks it never started Not
/// run.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tasks_solving_together_each_read_running_and_stop_together() {
    let wanted = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(3);
    let mut host = deck_host(LONG, 3);
    let mut controller = SimulationController::new();
    press_run(&mut host, &mut controller);
    frames_until(&mut host, &mut controller, |host, _| {
        solving(host) >= wanted
    });

    let under_way = runs::task_rows(&host.model);
    let running: Vec<&TaskRow> = under_way
        .iter()
        .filter(|row| matches!(row.state, TaskState::Running(_)))
        .collect();
    assert_eq!(
        running.len(),
        solving(&host),
        "every task solving reads Running: {under_way:#?}"
    );
    assert!(running.len() >= wanted, "{under_way:#?}");
    let record = &host.model.simulation.execution.started_tasks;
    for row in &running {
        assert!(row.ended.is_none(), "{row:?}");
        assert!(
            row.started.is_some_and(|started| record
                .iter()
                .any(|task| task.started == started && task.finished.is_none())),
            "a running task started when the run recorded it: {row:?} {record:?}"
        );
    }
    assert!(
        under_way
            .iter()
            .filter(|row| row.state == TaskState::Waiting)
            .all(|row| row.started.is_none()),
        "{under_way:#?}"
    );

    // Stop: every task solving reads Stopping at once, before the run has
    // answered, each keeping its bar.
    host.model
        .simulation
        .request_abort_active_run()
        .expect("the run is stoppable");
    let stopping = runs::task_rows(&host.model);
    for row in &under_way {
        let now = stopping
            .iter()
            .find(|other| other.task == row.task)
            .expect("the task is still a row");
        let expected = match row.state {
            TaskState::Running(percent) => TaskState::Stopping(percent),
            state => state,
        };
        assert_eq!(now.state, expected, "{stopping:#?}");
    }

    frames_until(&mut host, &mut controller, ended);
    assert_eq!(
        host.model.simulation.retained.runs[0].lifecycle,
        SimulationRunLifecycle::Aborted
    );
    let record = host.model.simulation.execution.started_tasks.clone();
    let stopped = runs::task_rows(&host.model);
    assert_eq!(stopped.len(), 6);
    for row in &stopped {
        let started = row.started.is_some();
        match row.state {
            TaskState::Stopped | TaskState::Done => assert!(started, "{row:?}"),
            TaskState::NotRun => assert!(!started && row.ended.is_none(), "{row:?}"),
            state => panic!("{state:?} after the run ended: {stopped:#?}"),
        }
    }
    assert_eq!(
        stopped
            .iter()
            .filter(|row| row.state != TaskState::NotRun)
            .count(),
        record.len(),
        "the tasks it started, and those alone: {record:?}"
    );
    for row in &running {
        assert!(
            stopped
                .iter()
                .any(|other| other.task == row.task && other.state == TaskState::Stopped),
            "a task solving when Stop was pressed was stopped: {stopped:#?}"
        );
    }
}

/// Two tasks solving at once each read their own percent, as far as each has
/// gone: the first, a fifth as long, ahead of the second. The toolbar's chip
/// still follows the first, the task the run follows.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tasks_solving_together_each_read_their_own_percent() {
    const SHORT_AND_LONG: &str = "* a task and one five times as long\n\
        V1 in 0 DC 0 SIN(0 1 1k)\n\
        R1 in out 1k\n\
        C1 out 0 100n\n\
        R2 out 0 1k\n\
        .tran 10u 1\n\
        .tran 10u 5\n\
        .end\n";
    let percent = |row: &TaskRow| match row.state {
        TaskState::Running(percent) => percent,
        _ => None,
    };
    let mut host = deck_host(SHORT_AND_LONG, 2);
    let mut controller = SimulationController::new();
    press_run(&mut host, &mut controller);
    let mut seen = None;
    frames_until(&mut host, &mut controller, |host, controller| {
        let rows = runs::task_rows(&host.model);
        let shares: Vec<u8> = rows.iter().filter_map(percent).collect();
        // Read once the leader is well on, where the long task trails far
        // behind: a busy machine can give either task's thread twice the
        // other's time, and just past the start either can be a point ahead.
        // Both have most of their way to go then, so a thread that starts
        // late is still seen solving beside the other.
        if shares.len() == 2
            && shares.iter().all(|share| *share >= 2)
            && shares.iter().any(|share| *share >= 20)
        {
            seen = Some((rows, host.model.simulation.execution.task_progress.clone()));
            return true;
        }
        ended(host, controller)
    });
    let (rows, chip) =
        seen.expect("both tasks were seen solving at once, the leader a fifth of the way or more");
    let share_of = |task: usize| {
        rows.iter()
            .find(|row| row.task.task == task)
            .and_then(percent)
            .unwrap_or_else(|| panic!("task {task} reads a percent: {rows:#?}"))
    };
    assert!(
        share_of(0) > share_of(1),
        "each task reads how far it has gone, the shorter one ahead: {rows:#?}"
    );
    assert_eq!(
        chip.as_ref().map(|chip| chip.task),
        Some(1),
        "the chip follows the first task: {chip:?}"
    );

    host.model
        .simulation
        .request_abort_active_run()
        .expect("the run is stoppable");
    frames_until(&mut host, &mut controller, ended);
}

/// A Run pressed while a run goes waits under the Runs tab's bar, by its name
/// and its tasks, and Remove takes it out before it starts.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_waiting_run_is_listed_and_remove_takes_it_out() {
    const SECOND: &str = "* second\nV1 in 0 DC 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n";
    let mut host = deck_host(LONG, 1);
    let mut controller = SimulationController::new();
    press_run(&mut host, &mut controller);
    frames_until(&mut host, &mut controller, |host, _| solving(host) >= 1);
    host.model
        .simulation
        .source
        .netlist_content
        .set(SECOND.to_owned());
    press_run(&mut host, &mut controller);
    frames_until(&mut host, &mut controller, |_, _| true);

    let waiting = runs::waiting_runs(&host.model).to_vec();
    assert_eq!(waiting.len(), 1, "the second press waits: {waiting:?}");
    assert_eq!(waiting[0].tasks, 1);
    assert!(!waiting[0].name.is_empty(), "{waiting:?}");
    assert_eq!(
        runs::waiting_words(&waiting[0]),
        (waiting[0].name.clone(), "1 task".to_owned()),
        "its line names it and counts its tasks"
    );
    assert_eq!(host.model.simulation.retained.runs.len(), 1);

    runs::remove_waiting_run(&mut host.model, waiting[0].ticket);
    frames_until(&mut host, &mut controller, |host, _| {
        runs::waiting_runs(&host.model).is_empty()
    });
    host.model
        .simulation
        .request_abort_active_run()
        .expect("the first run is stoppable");
    frames_until(&mut host, &mut controller, ended);
    // A frame more: a run still waiting would start now.
    frames_until(&mut host, &mut controller, |_, _| true);
    assert_eq!(
        host.model.simulation.retained.runs.len(),
        1,
        "the removed run never started"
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

/// Rerun failed asks for the failed task of the selected task's run, and
/// with nothing changed since, the task runs again into that run: its row
/// reads as it runs, not as it failed, and ends done beside the others.
/// Run this point again asks for the one task, by its place in the run.
#[test]
fn rerun_failed_runs_the_failed_task_again_into_its_run() {
    let mut host = run_generated_batches(four_corners(), 1);
    // A failure that does not come again.
    let run = &mut host.model.simulation.retained.runs[0];
    run.success = false;
    run.lifecycle = SimulationRunLifecycle::Failed;
    let analysis = &mut run.analyses[1];
    analysis.success = false;
    analysis.error_message = Some("Out of memory".to_owned());
    analysis.result_payload = None;
    let failed_task = analysis
        .provenance()
        .expect("a prepared result")
        .source_instance_id();
    let mut app = RSpiceApp::test_instance();
    app.state.model = host.model.clone();
    app.state.runs = host.runs.clone();
    app.state.workbench.activate(Workspace::Simulate);

    let before = rows(&app);
    let failed = before
        .iter()
        .find(|row| row.state == TaskState::Failed)
        .cloned()
        .expect("the failed task's row");
    let done = select(&mut app, 3);
    assert_eq!(done.state, TaskState::Done);
    runs::act_on_selected(&mut app, RunsCommand::RunAgain);
    let request = app
        .state
        .model
        .simulation
        .execution
        .run_again
        .take()
        .expect("the task is asked for");
    assert_eq!(request.words, format!("point {}", done.task.task + 1));
    assert_eq!(request.tasks.len(), 1);
    // A run of the one point alone is named by its corner.
    assert!(!done.corner.is_empty());
    assert_eq!(request.point.as_deref(), Some(done.corner.as_str()));

    app.state.workbench.runs_view.selected = Some(failed.task);
    assert_eq!(
        RunsCommand::RerunFailed
            .hint(Some(&failed), &before)
            .as_deref()
            .and_then(|hint| hint.split('.').next()),
        Some("Runs the 1 failed point of Run 1 again")
    );
    runs::act_on_selected(&mut app, RunsCommand::RerunFailed);
    let request = app
        .state
        .model
        .simulation
        .execution
        .run_again
        .take()
        .expect("the failed task is asked for");
    assert_eq!(request.tasks, vec![failed_task]);
    assert_eq!(request.words, "1 failed point");
    assert_eq!(request.point.as_deref(), Some(failed.corner.as_str()));

    host.model.simulation.execution.run_again = Some(request);
    let mut controller = SimulationController::new();
    let mut read_while_running = Vec::new();
    frames_until(&mut host, &mut controller, |host, controller| {
        let rows = runs::task_rows(&host.model);
        if !host.model.simulation.retained.runs[0]
            .lifecycle
            .is_terminal()
        {
            read_while_running.extend(
                rows.iter()
                    .filter(|row| row.task == failed.task)
                    .map(|row| row.state),
            );
        }
        ended(host, controller)
    });
    assert!(!read_while_running.is_empty(), "the task ran in its run");
    assert!(
        !read_while_running.contains(&TaskState::Failed),
        "{read_while_running:?}"
    );

    let simulation = &host.model.simulation;
    assert_eq!(
        simulation.retained.runs.len(),
        1,
        "{}",
        simulation.execution.status
    );
    assert_eq!(simulation.retained.runs[0].reruns.len(), 1);
    let after = runs::task_rows(&host.model);
    assert!(
        after.iter().all(|row| row.state == TaskState::Done),
        "{:?}",
        after.iter().map(|row| row.state).collect::<Vec<_>>()
    );
    // Every task keeps its time, the ones left alone with the one run again.
    assert!(
        after.iter().all(|row| row.seconds(0.0).is_some()),
        "{:?}",
        after.iter().map(|row| row.seconds(0.0)).collect::<Vec<_>>()
    );
    assert_eq!(
        RunsCommand::RerunFailed.refusal(&host.model, after.first(), &after),
        Some("No task of Run 1 failed or stopped.".to_owned())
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

/// The Runs tab drawn in a whole frame of the application.
fn runs_tab(mut app: RSpiceApp) -> crate::feature_tests::replay::Replay {
    app.state.workbench.console_visible = true;
    app.state.workbench.console_page = ConsolePage::Runs;
    let mut replay = crate::feature_tests::replay::Replay::of(app);
    replay.frames(Vec::new());
    replay
}

fn prompt(app: &RSpiceApp) -> String {
    app.state
        .prompt_text()
        .unwrap_or_default()
        .trim_end_matches('\u{a0}')
        .to_owned()
}

/// A greyed command of the bar pressed says why in a notice, as its
/// hover does, and does nothing else.
#[test]
fn a_greyed_bar_command_pressed_says_why() {
    let mut replay = runs_tab(app_after_run(four_corners()));

    replay.click("Open log", egui::accesskit::Role::Button);

    assert_eq!(prompt(&replay.app), "Select a task first.");
    assert!(
        replay.app.state.workbench.dock_shows(ConsolePage::Runs),
        "no log is opened"
    );
}

/// A tap on a row selects its task, and the status line names the task's
/// run by the name the reader gave it, which the row shows only as a number.
#[test]
fn a_tapped_row_names_its_run_on_the_status_line() {
    let mut app = app_after_run(four_corners());
    app.state.model.simulation.retained.runs[0].rename("bias check");
    let named = app.state.model.simulation.retained.runs[0]
        .name()
        .to_owned();
    let mut replay = runs_tab(app);
    let row = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.role == egui::accesskit::Role::Row && control.label.contains("-40"))
        .expect("a row for the cold corner");

    replay.click(&row.label, egui::accesskit::Role::Row);

    assert!(
        replay.app.state.workbench.runs_view.selected.is_some(),
        "the tap selects the task"
    );
    let said = prompt(&replay.app);
    let run = replay.app.state.model.simulation.retained.runs[0].id;
    assert!(
        said.starts_with(&format!("Run {run}, {named}: ")) && said.contains(" finished in "),
        "the status line names the run, the task and its state: {said}"
    );
}

/// A run renamed while the tab is open names its tasks by the new name: the
/// rows are built again, not kept with the name they were built with.
#[test]
fn a_run_renamed_while_the_tab_is_open_names_its_tasks_anew() {
    let mut replay = runs_tab(app_after_run(four_corners()));
    replay.app.state.model.simulation.retained.runs[0].rename("bias check");
    let named = replay.app.state.model.simulation.retained.runs[0]
        .name()
        .to_owned();
    let row = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.role == egui::accesskit::Role::Row && control.label.contains("-40"))
        .expect("a row for the cold corner");

    replay.click(&row.label, egui::accesskit::Role::Row);

    let said = prompt(&replay.app);
    let run = replay.app.state.model.simulation.retained.runs[0].id;
    assert!(
        said.starts_with(&format!("Run {run}, {named}: ")) && said.contains(" finished in "),
        "the status line names the run, the task and its state: {said}"
    );
}

/// Setup of this run, on a task's row, opens the view on the task's run,
/// listing only what the test now sets differently; a run that kept no
/// setup is refused in words, and nothing opens.
#[test]
fn setup_of_this_run_opens_on_the_tasks_run() {
    use rspice_app_simulate::workbench::state::{RunSetupDraft, SimulationWorkflowDialog};

    let mut app = app_after_run(four_corners());
    let row = select(&mut app, 2);
    assert_eq!(
        RunsCommand::RunSetup.refusal(&app.state.model, Some(&row), &rows(&app)),
        None
    );
    runs::act_on_selected(&mut app, RunsCommand::RunSetup);
    app.after_contribution();
    assert!(
        matches!(
            app.state.simulate.simulation_workflow,
            Some(SimulationWorkflowDialog::RunSetup(RunSetupDraft { run, all: false }))
                if run == row.task.run
        ),
        "{:?}",
        app.state.simulate.simulation_workflow
    );

    app.state.simulate.simulation_workflow = None;
    app.state.model.simulation.retained.runs[0].setup = None;
    let refusal = RunsCommand::RunSetup
        .refusal(&app.state.model, Some(&row), &rows(&app))
        .expect("a run with no setup is refused");
    assert!(refusal.ends_with("so it has no setup."), "{refusal}");
    runs::act_on_selected(&mut app, RunsCommand::RunSetup);
    app.after_contribution();
    assert!(app.state.simulate.simulation_workflow.is_none());
}
