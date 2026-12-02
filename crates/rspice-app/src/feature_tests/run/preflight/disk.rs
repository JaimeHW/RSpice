//! Run on the plan weighed against the drive its results go to, a drive the
//! tests pretend: a run that may write more than the drive has above its
//! reserve waits for Run anyway or Stop, with its numbers on the status line
//! and in the band above the plan. It is never refused for it: Run anyway
//! starts it. A run the drive has room for starts at once.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::accesskit::Role;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_simulation::execution::run_disk::{
    forget_results_drive_here, pretend_results_drive_here,
};

use super::engine::{binned_library, inverter_on_binned_pdk};
use super::*;
use crate::feature_tests::replay::Replay;

/// Whether a run of the plan was asked for or has started.
fn run_started(app: &RSpiceApp) -> bool {
    let simulation = &app.state.model.simulation;
    simulation.execution.trigger_simulation
        || simulation.execution.has_active_execution()
        || !simulation.retained.runs.is_empty()
}

/// Whether a frame's accessibility tree has a label that starts `text`.
fn says_first(output: &egui::FullOutput, text: &str) -> bool {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|update| {
            update
                .nodes
                .iter()
                .any(|(_, node)| node.label().is_some_and(|label| label.starts_with(text)))
        })
}

/// Whether a frame's accessibility tree says `text`.
fn says(output: &egui::FullOutput, text: &str) -> bool {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|update| {
            update
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some(text) || node.value() == Some(text))
        })
}

/// The inverter on its PDK, its plan's Run pressed on a results drive with
/// `free` bytes free, the check settled.
fn plan_run_on(free: &Arc<AtomicU64>) -> RSpiceApp {
    pretend_results_drive_here(Arc::clone(free));
    let mut app = inverter_on_binned_pdk(binned_library(None));
    app.state.workbench.workspace = Workspace::Design;
    start(&mut app.state, &mut app.simulation_controller, true);
    app.settle_preflight();
    app
}

/// Run on a drive with nothing above its reserve: the run, authorized,
/// waits, nothing dispatching; the status line and the band above the plan
/// say what it may write against what the drive has, and the run control is
/// Stop. Run anyway there starts it, and the log says so.
#[test]
fn a_plan_run_that_may_not_fit_above_the_reserve_waits_for_run_anyway() {
    let free = Arc::new(AtomicU64::new(0));
    let app = plan_run_on(&free);
    let warning = app
        .state
        .runs
        .preflight
        .held_for_disk
        .clone()
        .expect("the run waits for an answer");
    assert_eq!(warning.free_bytes, 0);
    assert_eq!(
        warning.reserve_bytes,
        app.state.model.preferences.disk_reserve_bytes()
    );
    assert!(!run_started(&app), "nothing dispatches");
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert!(app.command_key_enabled(ids::STOP_SIMULATION));
    assert!(!app.command_key_enabled(SimulateCommand::Run.key()));

    let mut replay = Replay::of(app);
    let output = replay.frame(Vec::new());
    let status = format!("Warning: {}", warning.status());
    assert!(says(&output, &status), "the status line says {status:?}");
    assert!(says(&output, &warning.numbers()), "the band says it");
    assert!(
        says_first(&output, "Stop the run waiting for disk space"),
        "the run control is Stop"
    );

    // The drive gains room while the run waits, so the run, once started,
    // does not pause.
    free.store(u64::MAX / 2, Ordering::Release);
    replay.click("Run anyway", Role::Button);
    assert!(replay.app.state.runs.preflight.held_for_disk.is_none());
    assert!(run_started(&replay.app), "Run anyway starts the run");
    assert!(
        replay
            .app
            .state
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message.ends_with("has above its reserve.")),
        "the log says it ran anyway"
    );
    forget_results_drive_here();
}

/// Stop drops the run held for disk space: nothing of it runs, and Run asks
/// again.
#[test]
fn stop_drops_a_plan_run_held_for_disk_space() {
    let mut app = plan_run_on(&Arc::new(AtomicU64::new(0)));
    assert!(app.state.runs.preflight.held_for_disk.is_some());

    app.execute_command_key(ids::STOP_SIMULATION);

    assert!(app.state.runs.preflight.held_for_disk.is_none());
    assert!(!run_started(&app), "nothing runs");
    assert!(app.command_key_enabled(SimulateCommand::Run.key()));
    forget_results_drive_here();
}

/// A run its drive has room for above the reserve starts at once.
#[test]
fn a_plan_run_with_room_above_the_reserve_starts_at_once() {
    let app = plan_run_on(&Arc::new(AtomicU64::new(u64::MAX / 2)));
    assert!(app.state.runs.preflight.held_for_disk.is_none());
    assert!(run_started(&app));
    forget_results_drive_here();
}
