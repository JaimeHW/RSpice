//! Running some of a run's tasks again, through the real store and the real
//! run path: the tasks fill the run they came from while its setup stands as
//! it ran, and make a run of their own once it has changed.

use super::*;
use crate::product::AnalysisInstanceId;
use crate::simulation::controller::test_execution::{MockExportWorkflowIo, pvt};
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use crate::state::RunAgainRequest;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};
use std::time::{Duration, Instant};

/// The divider with both resistors at `{r-k}`, an operating point its one
/// analysis, `k` at 1k and the plan's one axis sweeping `r` over `values`.
pub(super) fn sweep(values: &[&str]) -> RunTestHost {
    let mut state = pvt::divider();
    for component in &mut state.model.schematic.document_mut_for_test().components {
        if matches!(component.name.as_str(), "R1" | "R2") {
            "{r-k}".clone_into(&mut component.value);
        }
    }
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    let (analysis, _) = plan
        .insert(AnalysisKind::OperatingPoint)
        .expect("an operating point");
    plan.edit(analysis, |draft| {
        *draft = AnalysisDraft::for_kind(AnalysisKind::OperatingPoint);
    })
    .expect("its settings");
    let plan = plan.id();
    for (name, value) in [("r", "2k"), ("k", "1k")] {
        let variable = DesignVariable::new(
            name,
            value,
            DesignVariableQuantity::Dimensionless,
            "",
            None,
            true,
        )
        .expect("a well-formed variable");
        state
            .model
            .workspace
            .content
            .add_design_variable(plan, variable)
            .expect("the store takes the variable");
    }
    let mut axis = RunSetDimension::new("fixture-r", RunSetDimensionKind::Parameter, values);
    axis.target = AxisTarget::Variable {
        name: Some("r".to_owned()),
    };
    state.model.sim_setup.run_set.dimensions = vec![axis];
    state
}

/// Update `controller` until it holds no run.
pub(super) fn settle(controller: &mut SimulationController, state: &mut RunTestHost) {
    let export_io = MockExportWorkflowIo::default();
    controller.update(state, &export_io);
    let deadline = Instant::now() + Duration::from_secs(120);
    while controller.has_active_batch() {
        assert!(Instant::now() < deadline, "the run timed out");
        std::thread::sleep(Duration::from_millis(1));
        controller.update(state, &export_io);
    }
}

/// Run the plan as Run does, and hand back the controller that ran it.
pub(super) fn run_the_sweep(state: &mut RunTestHost) -> SimulationController {
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&*state)
        .expect("the sweep prepares");
    state.model.simulation.execution.trigger_simulation = true;
    settle(&mut controller, state);
    assert_eq!(state.model.simulation.retained.runs.len(), 1);
    controller
}

pub(super) fn the_run(state: &RunTestHost) -> &crate::state::SimulationRun {
    state.model.simulation.retained.runs.first().expect("a run")
}

fn instance(analysis: &crate::state::AnalysisResult) -> AnalysisInstanceId {
    analysis
        .provenance()
        .expect("a prepared result")
        .source_instance_id()
}

/// The run's tasks, in its order.
fn tasks_of(run: &crate::state::SimulationRun) -> Vec<AnalysisInstanceId> {
    run.prepared_receipt()
        .expect("a prepared run")
        .tasks()
        .iter()
        .map(|task| task.instance_id())
        .collect()
}

/// Mark each of the run's results with a start of its own, 1, 2, 3 seconds
/// past the epoch: a result that runs again is kept with its own.
fn stamp(state: &mut RunTestHost) {
    let run = state
        .model
        .simulation
        .retained
        .runs
        .first_mut()
        .expect("a run");
    for (index, analysis) in run.analyses.iter_mut().enumerate() {
        analysis.timestamp = (index + 1) as f64;
    }
}

fn stamps(run: &crate::state::SimulationRun) -> Vec<f64> {
    run.analyses
        .iter()
        .map(|analysis| analysis.timestamp)
        .collect()
}

/// Fail the run's result at `index` for a reason that does not come again,
/// as a solver that ran out of memory fails it.
pub(super) fn fail_once(state: &mut RunTestHost, index: usize) -> AnalysisInstanceId {
    let run = state
        .model
        .simulation
        .retained
        .runs
        .first_mut()
        .expect("a run");
    let analysis = &mut run.analyses[index];
    analysis.success = false;
    analysis.error_message = Some("Out of memory".to_owned());
    analysis.result_payload = None;
    let failed = instance(analysis);
    run.success = false;
    run.lifecycle = SimulationRunLifecycle::Failed;
    failed
}

pub(super) fn ask(state: &mut RunTestHost, tasks: Vec<AnalysisInstanceId>, words: &str) {
    let run = the_run(state).run_id;
    state.model.simulation.execution.run_again = Some(RunAgainRequest {
        run,
        tasks,
        words: words.to_owned(),
        point: None,
    });
}

pub(super) fn set_variable(state: &mut RunTestHost, name: &str, expression: &str) {
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a plan")
        .id();
    let variable = state
        .model
        .workspace
        .content
        .plan_data(plan)
        .expect("the plan's data")
        .design_variables
        .iter()
        .find(|variable| variable.name == name)
        .expect("the variable")
        .id;
    state
        .model
        .workspace
        .content
        .update_design_variable_expression(plan, variable, expression)
        .expect("the store takes the value");
}

fn history_is_valid(state: &RunTestHost) {
    crate::io::capture_simulation_results(&state.model.simulation)
        .validate()
        .expect("the history saves");
}

#[test]
fn rerun_failed_after_a_fix_the_test_does_not_own_makes_a_run_named_after_its_source() {
    let mut state = sweep(&["2k", "1k", "3k"]);
    let mut controller = run_the_sweep(&mut state);
    let source = the_run(&state).clone();
    assert_eq!(source.lifecycle, SimulationRunLifecycle::Failed);
    let failed = source
        .analyses
        .iter()
        .filter(|analysis| !analysis.success)
        .map(instance)
        .collect::<Vec<_>>();
    assert_eq!(
        failed,
        vec![tasks_of(&source)[1]],
        "the shorted point fails"
    );

    set_variable(&mut state, "k", "500");
    ask(&mut state, failed.clone(), "1 failed point");
    if let Some(request) = state.model.simulation.execution.run_again.as_mut() {
        request.point = Some("TT, 27 \u{b0}C, r = 1k".to_owned());
    }
    settle(&mut controller, &mut state);

    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 2, "{}", state.model.simulation.execution.status);
    let kept = runs
        .iter()
        .find(|run| run.id == source.id)
        .expect("the source run");
    assert_eq!(kept.lifecycle, SimulationRunLifecycle::Failed);
    assert!(kept.reruns.is_empty());
    assert_eq!(stamps(kept), stamps(&source));
    let again = runs
        .iter()
        .find(|run| run.id != source.id)
        .expect("a run of the failed point");
    assert_eq!(
        again.name(),
        format!(
            "Run {} \u{b7} Rerun of Run {}: TT, 27 \u{b0}C, r = 1k",
            again.id, source.id
        )
    );
    assert_eq!(
        again.own_name(),
        Some(format!("Rerun of Run {}: TT, 27 \u{b0}C, r = 1k", source.id).as_str())
    );
    assert_eq!(again.lifecycle, SimulationRunLifecycle::Completed);
    assert_eq!(tasks_of(again), failed);
    assert_eq!(again.analyses.len(), 1);
    assert!(
        again.analyses[0].success,
        "{:?}",
        again.analyses[0].error_message
    );
    history_is_valid(&state);
}

#[test]
fn rerun_failed_with_nothing_changed_fills_the_failed_point_of_the_same_run() {
    let mut state = sweep(&["2k", "3k", "4k"]);
    let mut controller = run_the_sweep(&mut state);
    let failed = fail_once(&mut state, 1);
    stamp(&mut state);

    ask(&mut state, vec![failed], "1 failed point");
    settle(&mut controller, &mut state);

    assert_eq!(
        state.model.simulation.retained.runs.len(),
        1,
        "{}",
        state.model.simulation.execution.status
    );
    let run = the_run(&state);
    assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed);
    assert!(run.success);
    assert_eq!(run.analyses.len(), 3);
    assert_eq!(
        run.analyses.iter().map(instance).collect::<Vec<_>>(),
        tasks_of(run)
    );
    assert!(
        run.analyses[1].success,
        "{:?}",
        run.analyses[1].error_message
    );
    let stamps = stamps(run);
    assert_eq!(
        (stamps[0], stamps[2]),
        (1.0, 3.0),
        "the others are untouched"
    );
    assert_ne!(stamps[1], 2.0, "the failed point ran again");
    assert_eq!(run.reruns.len(), 1);
    assert_eq!(run.reruns[0].tasks, vec![failed]);
    history_is_valid(&state);
}

#[test]
fn running_one_point_again_runs_that_task_alone_and_leaves_the_test_as_it_stood() {
    let mut state = sweep(&["2k", "3k", "4k"]);
    let mut controller = run_the_sweep(&mut state);
    stamp(&mut state);
    let revision = state.model.active_plan_revision();
    let run_set = state.model.sim_setup.run_set.clone();
    let third = tasks_of(the_run(&state))[2];

    ask(&mut state, vec![third], "point 3");
    settle(&mut controller, &mut state);

    assert_eq!(state.model.active_plan_revision(), revision);
    assert_eq!(state.model.sim_setup.run_set, run_set);
    assert_eq!(state.model.simulation.retained.runs.len(), 1);
    let run = the_run(&state);
    assert_eq!(run.reruns.len(), 1);
    assert_eq!(run.reruns[0].tasks, vec![third]);
    let stamps = stamps(run);
    assert_eq!((stamps[0], stamps[1]), (1.0, 2.0));
    assert_ne!(stamps[2], 3.0);
    assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed);
    history_is_valid(&state);
}

/// Stop pressed when the first of the tasks running again has finished puts
/// the run back too: none of them is kept without the others.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stopping_after_one_task_ran_again_puts_the_run_back_as_it_was() {
    let mut state = sweep(&["2k", "3k", "4k"]);
    let mut controller = run_the_sweep(&mut state);
    fail_once(&mut state, 0);
    stamp(&mut state);
    let before = the_run(&state).clone();

    let export_io = MockExportWorkflowIo::default();
    ask(&mut state, tasks_of(&before), "3 points");
    controller.update(&mut state, &export_io);
    crate::simulation::controller::test_execution::wait_until_finished_unpolled(&controller.runner);
    state
        .model
        .simulation
        .request_abort_active_run()
        .expect("the tasks run");
    settle(&mut controller, &mut state);

    assert_eq!(state.model.simulation.retained.runs.len(), 1);
    let run = the_run(&state);
    assert_eq!(run.lifecycle, before.lifecycle);
    assert_eq!(run.success, before.success);
    assert!(run.reruns.is_empty());
    assert_eq!(stamps(run), stamps(&before));
    assert!(!run.analyses[0].success);
    history_is_valid(&state);
}

/// When each of `tasks` started and ended in `run`.
fn times(
    run: &crate::state::SimulationRun,
    tasks: &[AnalysisInstanceId],
) -> Vec<Option<rspice_results::run::TaskTime>> {
    tasks
        .iter()
        .map(|task| run.task_time(*task).copied())
        .collect()
}

#[test]
fn every_ended_task_keeps_its_time_after_it_runs_again_and_after_later_runs() {
    let mut state = sweep(&["2k", "3k", "4k"]);
    let mut controller = run_the_sweep(&mut state);
    let source = the_run(&state).id;
    let tasks = tasks_of(the_run(&state));
    let first = times(the_run(&state), &tasks);
    assert!(first.iter().all(Option::is_some), "{first:?}");

    let failed = fail_once(&mut state, 1);
    ask(&mut state, vec![failed], "1 failed point");
    settle(&mut controller, &mut state);
    assert_eq!(state.model.simulation.retained.runs.len(), 1);
    let filled = times(the_run(&state), &tasks);
    assert_eq!(
        (filled[0], filled[2]),
        (first[0], first[2]),
        "the tasks left alone keep their times"
    );
    let again = filled[1].expect("the task run again has its new time");
    let before = first[1].expect("its first time");
    assert!(again.started >= before.ended, "{again:?} after {before:?}");

    set_variable(&mut state, "k", "500");
    ask(&mut state, vec![tasks[0]], "point 1");
    settle(&mut controller, &mut state);
    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 2, "{}", state.model.simulation.execution.status);
    let kept = runs
        .iter()
        .find(|run| run.id == source)
        .expect("the first run");
    assert_eq!(times(kept, &tasks), filled, "a later run leaves them");
    let later = runs
        .iter()
        .find(|run| run.id != source)
        .expect("the later run");
    assert!(later.task_time(tasks[0]).is_some());

    let saved = crate::io::capture_simulation_results(&state.model.simulation);
    let saved_source = saved
        .runs
        .iter()
        .find(|run| run.id == source)
        .expect("the first run is saved");
    assert_eq!(saved_source.task_times.len(), tasks.len(), "saved with it");
    history_is_valid(&state);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stopping_tasks_that_run_again_puts_their_run_back_as_it_was() {
    let mut state = sweep(&["2k", "3k", "4k"]);
    let mut controller = run_the_sweep(&mut state);
    fail_once(&mut state, 0);
    stamp(&mut state);
    let before = the_run(&state).clone();

    // The tasks wait to solve until the hold is let go, so Stop finds them
    // running however fast the machine would have solved them.
    let threads = rspice_simulation::runner::TestTaskPool::new(1);
    controller.solve_tasks_in(&threads);
    let hold = threads.hold();
    let export_io = MockExportWorkflowIo::default();
    ask(&mut state, tasks_of(&before), "3 points");
    controller.update(&mut state, &export_io);
    let execution = &state.model.simulation.execution;
    assert!(execution.is_running, "{}", execution.status);
    assert!(!the_run(&state).lifecycle.is_terminal());
    let running = execution.active_execution.expect("the tasks run");
    let execution = &mut state.model.simulation.execution;
    execution.abort_request = Some(running);
    execution.trigger_abort = true;
    controller.update(&mut state, &export_io);
    drop(hold);
    settle(&mut controller, &mut state);

    assert_eq!(state.model.simulation.retained.runs.len(), 1);
    let run = the_run(&state);
    assert_eq!(run.lifecycle, before.lifecycle);
    assert_eq!(run.success, before.success);
    assert!(run.reruns.is_empty());
    assert_eq!(stamps(run), stamps(&before));
    assert_eq!(run.elapsed_time, before.elapsed_time);
    assert!(!run.analyses[0].success);
    history_is_valid(&state);
}
