//! The run every page shows, after a run is made on another page.

use egui::accesskit::Role;
use rspice_app_state::state::{Point, SimulationRun};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::workbench_session::{ConsolePage, WorkspaceDocumentId};

use crate::feature_tests::engineer::{Engineer, output_value};
use crate::feature_tests::simulate::saved_outputs::{add_output, divider};

/// The last value of V(out) in the run the pages show, which the plot draws
/// and Verify and Outputs judge.
fn out_shown(e: &Engineer) -> f64 {
    e.replay
        .app
        .state
        .model
        .simulation
        .active_run()
        .expect("a run is shown")
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find(|trace| trace.name.eq_ignore_ascii_case("V(out)"))
        .and_then(|trace| trace.y.ends().map(|(_, last)| last))
        .expect("the run holds V(out)")
}

fn assert_shows(e: &Engineer, run: &SimulationRun, out: f64) {
    let simulation = &e.replay.app.state.model.simulation;
    assert_eq!(
        simulation.active_run().map(|shown| shown.run_id),
        Some(run.run_id)
    );
    assert!((out_shown(e) - out).abs() < 1e-6, "{}", out_shown(e));
    let read = output_value(&e.replay.app, "max(V(out))");
    assert!(
        matches!(&read, Some(Ok(value)) if (value - out).abs() < 1e-6),
        "{read:?}"
    );
}

/// 1 V across 1 kΩ and 1 kΩ is 0.5 V at `out`. Results opened once on that
/// run keeps no hold of it: the lower resistor made 3 kΩ and the plan run
/// from the drawing, with the plot open under it, every page shows the new
/// run's 0.75 V, Results among them.
#[test]
fn a_run_from_the_drawing_shows_everywhere_after_results_was_opened() {
    let mut engineer = Engineer::new_project("divider");
    let e = &mut engineer;
    divider(e);
    add_output(e, "out", "max(V(out))", true);
    e.top_sheet();
    let first = e.run();
    e.step(Vec::new());
    assert_shows(e, &first, 0.5);

    e.replay.app.state.workbench.activate(Workspace::Results);
    for _ in 0..3 {
        e.step(Vec::new());
    }
    assert_shows(e, &first, 0.5);

    e.top_sheet();
    e.tap(Point::new(400, 100));
    e.field("Resistance, \u{3a9}", "3k");
    e.escape();
    let second = e.run();
    for _ in 0..3 {
        e.step(Vec::new());
    }
    let workbench = &e.replay.app.state.workbench;
    assert_eq!(workbench.workspace, Workspace::Design);
    assert!(workbench.console_visible && workbench.console_page == ConsolePage::Plot);
    assert_shows(e, &second, 0.75);

    e.press("Open in Results", Role::Button);
    for _ in 0..3 {
        e.step(Vec::new());
    }
    assert_shows(e, &second, 0.75);
    let sessions = &e.replay.app.state.workbench.window_session;
    assert_eq!(
        sessions.active_document(sessions.current(), Workspace::Results),
        Some(&WorkspaceDocumentId::ResultDataset(second.dataset_id))
    );
}
