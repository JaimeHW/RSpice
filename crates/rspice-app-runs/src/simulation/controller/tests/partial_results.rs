//! A transient that is stopped or fails keeps what it had solved.
//!
//! Each run here is a deck's, pressed and driven frame by frame through the
//! real controller, solver and results store.

use super::*;
use std::time::{Duration, Instant};

/// How long a run here may take before it is taken to have hung.
const LIMIT: Duration = Duration::from_secs(180);

/// `deck` pressed Run on, and framed until `done` says so.
fn run_until(
    deck: &str,
    mut done: impl FnMut(&mut RunTestHost, &SimulationController) -> bool,
) -> RunTestHost {
    let mut state = RunTestHost::default();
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
    state.model.simulation.execution.trigger_simulation = true;
    let export_io = MockExportWorkflowIo::default();
    let deadline = Instant::now() + LIMIT;
    loop {
        controller.update(&mut state, &export_io);
        if done(&mut state, &controller) {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "the run timed out: {}",
            state.model.simulation.execution.status
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The run's one analysis, which ended without a result: every signal it
/// kept, read from the results store.
fn ended(state: &RunTestHost, lifecycle: SimulationRunLifecycle) -> &AnalysisResult {
    let run = &state.model.simulation.retained.runs[0];
    assert_eq!(run.lifecycle, lifecycle);
    assert!(!run.success);
    assert_eq!(run.analyses.len(), 1);
    let analysis = &run.analyses[0];
    assert!(!analysis.success);
    assert!(!analysis.is_live_partial(), "nothing of an ended run runs");
    assert!(
        analysis
            .waveforms
            .iter()
            .all(|waveform| waveform.y.is_stored()),
        "its samples are in the results store"
    );
    analysis
}

fn signal(analysis: &AnalysisResult, name: &str) -> (Vec<f64>, Vec<f64>) {
    let waveform = analysis
        .waveforms
        .iter()
        .find(|waveform| waveform.name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| {
            let names: Vec<_> = analysis.waveforms.iter().map(|kept| &kept.name).collect();
            panic!("{name} is kept: {names:?}")
        });
    let read = |values: &rspice_results::waveform::WaveformValues| {
        values.read_whole().expect("the samples are read").to_vec()
    };
    (read(&waveform.x), read(&waveform.y))
}

/// Stop pressed while a transient solves: the run ends as stopped and keeps
/// every point the transient had accepted, the ones a whole run has at the
/// same places, and not the thinned ones of the live plot.
#[test]
fn a_stopped_transient_keeps_every_point_it_solved() {
    const DECK: &str = "* a long transient\n\
        V1 in 0 DC 0 SIN(0 1 1k)\n\
        R1 in out 1k\n\
        C1 out 0 100n\n\
        .tran 10u 200m\n\
        .end\n";
    let whole = run_until(DECK, |_, controller| !controller.has_active_batch());
    let whole = &whole.model.simulation.retained.runs[0].analyses[0];
    // Progress measures simulated time. With adaptive steps, 10% of this
    // deck can still have fewer than the 1001 accepted samples checked below.
    let stop_after = whole.waveforms[0].x.read_whole().unwrap()[1000];
    let mut pressed = false;
    let stopped = run_until(DECK, |state, controller| {
        if !pressed
            && matches!(controller.runner.status(), SimulationStatus::Transient { time, .. } if time > stop_after)
        {
            pressed = true;
            state
                .model
                .simulation
                .request_abort_active_run()
                .expect("the run is stoppable");
        }
        !controller.has_active_batch()
    });
    assert!(pressed, "the run solves long enough to be stopped");
    let analysis = ended(&stopped, SimulationRunLifecycle::Aborted);
    assert_eq!(
        analysis.error_message.as_deref(),
        Some("Simulation aborted by user")
    );
    assert_eq!(analysis.waveforms.len(), whole.waveforms.len());
    for waveform in &whole.waveforms {
        let (times, values) = signal(analysis, &waveform.name);
        let (whole_times, whole_values) = signal(whole, &waveform.name);
        assert!(
            times.len() > 1000 && times.len() < whole_times.len(),
            "{} of {} points",
            times.len(),
            whole_times.len()
        );
        assert_eq!(times, whole_times[..times.len()], "{}", waveform.name);
        assert_eq!(values, whole_values[..times.len()], "{}", waveform.name);
    }
}

/// A transient that fails keeps its waveforms up to the point it failed at,
/// however quickly it did: here at a load that has no operating point once
/// its supply passes 1 V.
#[test]
fn a_transient_that_fails_keeps_its_waveforms_up_to_the_failure() {
    const DECK: &str = "* a load without a solution above 1 V\n\
        V1 in 0 PULSE(0 3.3 50u 100u 100u 100u 400u)\n\
        R1 in out 20\n\
        Bload out 0 I = V(out) > 1 ? 1 : 0\n\
        .tran 0.1u 300u\n\
        .end\n";
    let failed = run_until(DECK, |_, controller| !controller.has_active_batch());
    let analysis = ended(&failed, SimulationRunLifecycle::Failed);
    let message = analysis.error_message.as_deref().expect("it says why");
    assert_ne!(message, "Simulation aborted by user");
    let supply = analysis
        .waveforms
        .iter()
        .find(|waveform| waveform.name.to_ascii_lowercase().contains("in"))
        .expect("the supply is kept");
    let (times, values) = signal(analysis, &supply.name);
    let edge = 50e-6 + 100e-6 / 3.3;
    let (last, volts) = (times.last().unwrap(), values.last().unwrap());
    assert!(
        (last - edge).abs() < 1e-6,
        "the last point is at {last:e} s"
    );
    assert!(
        (volts - 1.0).abs() < 0.05,
        "the supply is at {volts} V there"
    );
}
