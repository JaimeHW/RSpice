//! A run paused for disk space, on a results drive the tests pretend. It
//! pauses where the drive comes down to the reserve and says so where its
//! state shows and in its log; Resume without room keeps it paused, and
//! Resume with room writes on to the end. Stop while it is paused ends it.
//! Every task of a corners run solving at once pauses with it.
//!
//! Each run is pressed and driven frame by frame through the real
//! controller and store, as the application does.

use super::*;
use rspice_app_state::workbench::preferences::ScalarPreference;
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation::execution::run_disk::{
    forget_results_drive_here, pretend_results_drive_here,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const GIB: u64 = 1 << 30;

/// One transient, which writes its rows to a results store.
const TRANSIENT: &str = "* one transient\n\
    V1 in 0 DC 0 SIN(0 1 1k)\n\
    R1 in out 1k\n\
    C1 out 0 100n\n\
    .tran 10u 50m\n\
    .end\n";

/// The transient at three temperature corners, each corner a task.
const CORNERS: &str = "* a transient at three corners\n\
    V1 in 0 DC 0 SIN(0 1 1k)\n\
    R1 in out 1k TC1=0.01\n\
    C1 out 0 100n\n\
    .step temp list -40 27 125\n\
    .tran 10u 50m\n\
    .end\n";

/// How long a run here may take before it is taken to have hung.
const LIMIT: Duration = Duration::from_secs(180);

/// The corners solving at once: three, on a machine with the cores.
fn corners_at_once() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(3)
}

/// Drive frames until `done` says so.
fn frames_until(
    state: &mut RunTestHost,
    controller: &mut SimulationController,
    mut done: impl FnMut(&RunTestHost, &SimulationController) -> bool,
) {
    let export_io = MockExportWorkflowIo::default();
    let deadline = Instant::now() + LIMIT;
    loop {
        controller.update(state, &export_io);
        if done(state, controller) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the run timed out: {}",
            state.model.simulation.execution.status
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Drive frames for `span`.
fn frames_for(state: &mut RunTestHost, controller: &mut SimulationController, span: Duration) {
    let until = Instant::now() + span;
    frames_until(state, controller, |_, _| Instant::now() >= until);
}

/// Run `deck` on a results drive with what `free` says free, three tasks at
/// once, until the run pauses.
fn paused_run(deck: &str, free: &Arc<AtomicU64>) -> (RunTestHost, SimulationController) {
    let mut state = RunTestHost::default();
    state
        .model
        .preferences
        .set_scalar(ScalarPreference::SimultaneousTasks, 3)
        .expect("the count is one the preference holds");
    state.model.simulation.execution.run_intent = SimulationRunIntent::ManualDeck;
    state
        .model
        .simulation
        .source
        .netlist_content
        .set(deck.to_owned());
    let mut controller = SimulationController::new();
    controller
        .prepare_deck_run(&state)
        .expect("the fixture deck prepares");
    pretend_results_drive_here(Arc::clone(free));
    state.model.simulation.execution.trigger_simulation = true;
    frames_until(&mut state, &mut controller, |state, _| {
        state.model.simulation.execution.disk_paused.is_some()
    });
    forget_results_drive_here();
    (state, controller)
}

/// The lines of the run's own log that start `start`.
fn log_lines(state: &RunTestHost, start: &str) -> usize {
    state
        .model
        .simulation
        .retained
        .runs
        .last()
        .map_or(0, |run| {
            run.log
                .lines()
                .iter()
                .filter(|line| line.message.starts_with(start))
                .count()
        })
}

/// The run that ran last.
fn the_run(state: &RunTestHost) -> &crate::state::SimulationRun {
    state.model.simulation.retained.runs.last().expect("a run")
}

#[test]
fn a_run_pauses_at_the_reserve_and_resume_writes_on_once_there_is_room() {
    let free = Arc::new(AtomicU64::new(GIB));
    let (mut state, mut controller) = paused_run(TRANSIENT, &free);
    let reserve = state.model.preferences.disk_reserve_bytes();
    let pause = state
        .model
        .simulation
        .execution
        .disk_paused
        .clone()
        .expect("the run is paused");
    assert_eq!((pause.free_bytes, pause.reserve_bytes), (GIB, reserve));
    assert_eq!(state.model.simulation.execution.phase, Some(pause.status()));
    assert_eq!(
        log_lines(&state, "Paused: "),
        1,
        "the run's log says it paused"
    );
    frames_for(&mut state, &mut controller, Duration::from_millis(200));
    assert!(controller.has_active_batch(), "a paused run waits");

    // Resume on a drive still low looks again, and the run stays paused.
    state.model.simulation.execution.resume_disk_pause = true;
    frames_for(&mut state, &mut controller, Duration::from_millis(50));
    assert!(state.model.simulation.execution.disk_paused.is_some());
    assert_eq!(log_lines(&state, "Paused: "), 2, "and says so again");

    free.store(reserve + 4 * GIB, Ordering::Release);
    state.model.simulation.execution.resume_disk_pause = true;
    frames_until(&mut state, &mut controller, |_, controller| {
        !controller.has_active_batch()
    });
    assert_eq!(state.model.simulation.execution.disk_paused, None);
    assert_eq!(
        log_lines(&state, "Resumed: "),
        1,
        "the run's log says it went on"
    );
    assert_eq!(the_run(&state).lifecycle, SimulationRunLifecycle::Completed);
}

#[test]
fn stop_ends_a_run_paused_for_disk_space() {
    let (mut state, mut controller) = paused_run(TRANSIENT, &Arc::new(AtomicU64::new(0)));
    let running = state
        .model
        .simulation
        .execution
        .active_execution
        .expect("the run runs");
    let execution = &mut state.model.simulation.execution;
    execution.abort_request = Some(running);
    execution.trigger_abort = true;
    frames_until(&mut state, &mut controller, |_, controller| {
        !controller.has_active_batch()
    });
    assert_eq!(the_run(&state).lifecycle, SimulationRunLifecycle::Aborted);
    assert_eq!(state.model.simulation.execution.disk_paused, None);
}

#[test]
fn every_corner_solving_at_once_pauses_and_resume_writes_them_all_on() {
    let free = Arc::new(AtomicU64::new(0));
    let (mut state, mut controller) = paused_run(CORNERS, &free);
    let wanted = corners_at_once();
    frames_until(&mut state, &mut controller, |state, _| {
        state.model.simulation.execution.started_tasks.len() >= wanted
    });
    frames_for(&mut state, &mut controller, Duration::from_millis(300));
    let started = &state.model.simulation.execution.started_tasks;
    assert!(
        started.iter().all(|task| task.finished.is_none()),
        "no corner gets past the reserve: {started:?}"
    );
    assert_eq!(
        log_lines(&state, "Paused: "),
        1,
        "the run pauses once, whatever pauses in it"
    );

    free.store(
        state.model.preferences.disk_reserve_bytes() + 4 * GIB,
        Ordering::Release,
    );
    state.model.simulation.execution.resume_disk_pause = true;
    frames_until(&mut state, &mut controller, |_, controller| {
        !controller.has_active_batch()
    });
    let run = the_run(&state);
    assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed);
    assert!(
        run.analyses
            .iter()
            .filter(|analysis| analysis.success)
            .count()
            >= 3,
        "every corner wrote on to its end"
    );
}
