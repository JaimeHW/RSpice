//! Where a run of several tasks stands, as the controller states it while the
//! run goes: its place, and the time left by what the run has measured.

use super::*;
use crate::simulation::controller::test_execution;

/// A deck started as a run, its first task taken by the engine. Its tasks
/// solve one at a time, so each is stated as it starts, its turn not passed
/// while another solves beside it. They solve in `threads` when it is given.
fn start_deck(
    source: &str,
    threads: Option<&rspice_simulation::runner::TestTaskPool>,
) -> (RunTestHost, SimulationController) {
    let mut state = RunTestHost::default();
    state
        .model
        .preferences
        .set_scalar(
            rspice_app_state::workbench::preferences::ScalarPreference::SimultaneousTasks,
            1,
        )
        .expect("the count is one the preference holds");
    state.model.simulation.execution.run_intent = SimulationRunIntent::ManualDeck;
    state
        .model
        .simulation
        .source
        .netlist_content
        .set(source.to_owned());
    let mut controller = SimulationController::new();
    if let Some(threads) = threads {
        controller.solve_tasks_in(threads);
    }
    controller
        .prepare_deck_run(&state)
        .expect("the fixture deck prepares");
    state.model.simulation.execution.trigger_simulation = true;
    controller.update(&mut state, &MockExportWorkflowIo::default());
    assert!(controller.current_run_id.is_some(), "the fixture deck ran");
    (state, controller)
}

/// A run of one task has no place among others to state, and no time left.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn task_progress_is_not_stated_for_a_run_of_one_task() {
    let export_io = MockExportWorkflowIo::default();
    let (mut state, mut controller) = start_deck(
        "* one task\n\
         V1 in 0 DC 1\n\
         R1 in 0 1k\n\
         .op\n\
         .end\n",
        None,
    );
    while controller.has_active_batch() {
        assert_eq!(state.model.simulation.execution.task_progress, None);
        test_execution::wait_until_settled(&controller);
        controller.update(&mut state, &export_io);
    }
    assert_eq!(state.model.simulation.execution.task_progress, None);
}

/// Nothing is forecast until a task has finished to measure the rest by,
/// unless the running task's own progress measures it; once the operating
/// point has finished, the sweep after it is costed at its pace.
///
/// Each task waits for the one thread of its pool until the test lets it
/// solve: a frame polls the task it starts, so a task fast enough to finish
/// first would be taken before the state this test reads was stated.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn task_progress_states_the_time_left_once_a_task_has_measured_it() {
    let export_io = MockExportWorkflowIo::default();
    let threads = rspice_simulation::runner::TestTaskPool::new(1);
    let held = threads.hold();
    let (mut state, mut controller) = start_deck(
        "* two tasks\n\
         V1 in 0 DC 1\n\
         R1 in out 1k\n\
         R2 out 0 1k\n\
         .op\n\
         .dc V1 0 1 0.5\n\
         .end\n",
        Some(&threads),
    );
    let progress = |state: &RunTestHost| {
        state
            .model
            .simulation
            .execution
            .task_progress
            .clone()
            .expect("a run of two tasks states its place")
    };
    let first = progress(&state);
    assert_eq!((first.task, first.tasks), (1, 2));
    assert_eq!(
        first.left, None,
        "nothing measures the sweep while the operating point runs"
    );

    drop(held);
    test_execution::wait_until_finished_unpolled(&controller.runner);
    let held = threads.hold();
    test_execution::poll_until_kept(&mut controller, &mut state, &export_io);
    drop(held);
    let second = progress(&state);
    assert_eq!((second.task, second.tasks), (2, 2));
    assert!(
        second.left.is_some(),
        "the finished operating point measures the sweep: {second:?}"
    );
}
