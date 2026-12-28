//! The run every page shows, after a run is made on another page, and the
//! run a saved document shows after its test ran again.

use egui::accesskit::Role;
use rspice_app_results::workbench::documents::result_document::working_view;
use rspice_app_state::product::{DatasetId, ResultDocumentId};
use rspice_app_state::state::{ComponentType, Point, SimulationRun};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::document_bar::activate_document_by_id;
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

/// The one run every pane of the saved document `document_id` reads.
fn document_run(e: &Engineer, document_id: ResultDocumentId) -> Option<DatasetId> {
    let content = &e.replay.app.state.model.workspace.content;
    let mut read = content
        .visualization_document(document_id)
        .expect("the project keeps the document")
        .panes()
        .iter()
        .map(|pane| pane.binding.expect("a pane reads a run").dataset.dataset_id);
    let run = read.next();
    assert!(read.all(|other| Some(other) == run));
    run
}

/// Whether the bar over the document says `state` of it.
fn bar_says(e: &mut Engineer, state: &str) -> bool {
    let shown = e.step(Vec::new());
    shown
        .iter()
        .any(|control| control.label == state || control.value == state)
}

/// A view saved as a document stays on Latest: it moves to each new run of
/// its test. The design edited while a run was going, the document moves to
/// that run too, and says that the design has changed since.
#[test]
fn a_saved_document_follows_its_test_and_says_when_the_design_changed() {
    let mut engineer = Engineer::new_project("followed");
    let e = &mut engineer;
    divider(e);
    e.top_sheet();
    let first = e.run();
    e.replay.app.state.workbench.activate(Workspace::Results);
    e.step(Vec::new());
    let state = &mut e.replay.app.state;
    let view = working_view::view_of_run(state.results_reads(), first.dataset_id)
        .expect("the run has a view");
    let document = working_view::save_as_document(&mut state.results_parts(), view, "Review")
        .expect("the view is saved");
    assert!(activate_document_by_id(
        state,
        &WorkspaceDocumentId::VisualizationDocument(document)
    ));
    assert!(bar_says(e, "Latest"));
    assert!(!bar_says(e, "Historical"));
    assert_eq!(document_run(e, document), Some(first.dataset_id));

    let second = e.run();
    e.step(Vec::new());
    assert_eq!(document_run(e, document), Some(second.dataset_id));
    assert!(bar_says(e, "Latest"));
    assert!(!bar_says(e, "Historical"));

    let mut edited = false;
    let third = e.run_with(|app| {
        edited = true;
        let drawn = app.state.model.schematic.document_mut_for_test();
        let mut parts = drawn.components.iter_mut();
        parts
            .find(|part| part.kind == ComponentType::Resistor)
            .expect("the divider holds a resistor")
            .value = "2k".to_owned();
    });
    assert!(edited, "the design was edited before the run ended");
    e.step(Vec::new());
    assert_eq!(document_run(e, document), Some(third.dataset_id));
    assert!(bar_says(e, "Latest"));
    assert!(bar_says(e, "Historical"));
    let changed = format!("The circuit has changed since Run {}.", third.id);
    let shown = e.step(Vec::new());
    assert!(
        shown
            .iter()
            .any(|control| control.description.starts_with(&changed)),
        "{changed}"
    );
}
