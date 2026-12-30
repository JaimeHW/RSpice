//! Markers on the curves a strip draws beside its own signals: an expression
//! plotted on it, and a signal of another run drawn over it. Each is placed
//! by the click a reader makes on the drawn curve.

use super::cursors::whole_frame;
use super::lanes::{strip, theme_context};
use super::*;
use crate::state::{AnalysisResult, AnalysisType, RetainedTrace};
use crate::workbench::documents::result_document::set_result_quantity_ticked;
use egui::epaint::ClippedShape;
use rspice_results::result_presentation::{SourceWaveformPresentationKey, TracePresentationKey};
use rspice_results::visualization_document::MarkerCurve;
use rspice_results_ui::selection::ResultBrowserSelectionKey;

/// The run before reads `V(out)` as `10 + x`, and the one shown as `x`; both
/// stand apart from the expression `V(out) + 5`, so each curve is nearest to
/// a click on it alone.
const EXPRESSION: &str = "V(out) + 5";

fn add_run(host: &mut ResultsTestHost, offset: f64) {
    let x: Vec<f64> = (0..=100).map(|index| f64::from(index) / 100.0).collect();
    let y: Vec<f64> = x.iter().map(|x| x + offset).collect();
    let run = host.model.simulation.start_run();
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(out)", x, y, "#00aaff").with_unit("V"),
        ]),
    );
    run.lifecycle = rspice_results::run::SimulationRunLifecycle::Completed;
}

/// The middle of the longest line stroked in `color`.
fn middle_of(shapes: &[ClippedShape], color: egui::Color32) -> egui::Pos2 {
    fn walk(shape: &egui::Shape, color: egui::Color32, best: &mut (f32, egui::Pos2)) {
        let mut line = |points: &[egui::Pos2]| {
            let (Some(first), Some(last)) = (points.first(), points.last()) else {
                return;
            };
            if (last.x - first.x).abs() > best.0 {
                *best = ((last.x - first.x).abs(), first.lerp(*last, 0.5));
            }
        };
        match shape {
            egui::Shape::LineSegment { points, stroke } if stroke.color == color => line(points),
            egui::Shape::Path(path)
                if path.stroke.color == egui::epaint::ColorMode::Solid(color) =>
            {
                line(&path.points);
            }
            egui::Shape::Vec(inner) => inner.iter().for_each(|shape| walk(shape, color, best)),
            _ => {}
        }
    }
    let mut best = (0.0, egui::Pos2::ZERO);
    for clipped in shapes {
        walk(&clipped.shape, color, &mut best);
    }
    assert!(best.0 > 100.0, "a curve in {color:?} is drawn");
    best.1
}

/// Click `at` with the marker tool armed, and tell the anchor and the X of
/// the marker it placed.
fn mark_at(
    ctx: &egui::Context,
    host: &mut ResultsTestHost,
    at: egui::Pos2,
) -> (WaveformPresentationKey, f64) {
    if !host.results.results.session.marker_tool.is_armed() {
        host.results.results.session.toggle_marker_tool();
    }
    let before = host.results.results.session.document_markers.len();
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    for event in [egui::Event::PointerMoved(at), button(true), button(false)] {
        whole_frame(ctx, &mut host.results_parts(), vec![event]);
    }
    whole_frame(ctx, &mut host.results_parts(), Vec::new());
    let markers = &host.results.results.session.document_markers;
    assert_eq!(markers.len(), before + 1, "the click places one marker");
    let placed = markers.last().expect("the marker");
    let placed = (placed.anchor.clone(), placed.x);
    // The label form opens over the plot; the next click is the plot's again
    // once it is closed.
    host.results.results.session.marker_edit = None;
    whole_frame(ctx, &mut host.results_parts(), Vec::new());
    placed
}

/// A marker clicked on an expression, or on another run's signal, is on that
/// curve and not on the strip's own signal nearest to it, reads that curve,
/// and is there when the project is opened again.
#[test]
fn a_marker_stands_on_an_expression_and_on_another_runs_signal() {
    let mut host = ResultsTestHost::default();
    add_run(&mut host, 10.0);
    add_run(&mut host, 0.0);
    host.quick_frame();
    let (shown, other) = {
        let runs = &host.model.simulation.retained.runs;
        let key = |run: &crate::state::SimulationRun| {
            AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0])
        };
        let active = host.model.simulation.active_run().expect("the run shown");
        let other = runs
            .iter()
            .find(|run| run.dataset_id != active.dataset_id)
            .expect("the run before");
        (key(active), key(other))
    };
    set_result_quantity_ticked(
        &mut host.results_parts(),
        &ResultBrowserSelectionKey::Waveform(SourceWaveformPresentationKey::new(other, "V(out)")),
        true,
    );
    host.results
        .results
        .add_expression_trace(&host.model.simulation, shown, EXPRESSION.to_owned())
        .expect("the strip takes the expression");
    let ctx = theme_context();
    for _ in 0..3 {
        whole_frame(&ctx, &mut host.results_parts(), Vec::new());
    }
    let shapes = whole_frame(&ctx, &mut host.results_parts(), Vec::new());
    let models = strip(&mut host);
    let own_colour = models[0].traces[0].color;
    let expression_colour = super::super::expressions::resolve_strip_exprs(
        &mut host.results_parts(),
        &models[0],
        &Tokens::get(&ctx),
    )[0]
    .color;

    // The other run's curve is in a paler ink of the same hue. It stands as
    // far above the expression as the expression stands above the signal of
    // the run shown.
    let on_own = middle_of(&shapes, own_colour);
    let at_expression = middle_of(&shapes, expression_colour);
    let at_other = on_own + (at_expression - on_own) * 2.0;

    let (on_expression, x) = mark_at(&ctx, &mut host, at_expression);
    assert_eq!(
        on_expression.trace,
        TracePresentationKey::of_expression(EXPRESSION.to_owned(), 0)
    );
    assert!((x - 0.5).abs() < 0.02, "it is where the click was: {x}");
    let (on_other, _) = mark_at(&ctx, &mut host, at_other);
    assert_eq!(on_other.analysis, other, "it is on the other run's signal");
    assert_eq!(on_other.trace.source_name, "V(out)");

    let mut reopened = host.reopened();
    reopened.quick_frame();
    for host in [&mut host, &mut reopened] {
        let documents = &host.model.workspace.content.visualization_documents;
        let kept: Vec<&MarkerCurve> = documents
            .iter()
            .flat_map(|document| document.markers())
            .map(|marker| &marker.on)
            .collect();
        assert_eq!(
            kept,
            [
                &MarkerCurve::Expression {
                    text: EXPRESSION.to_owned(),
                    member: 0
                },
                &MarkerCurve::OtherRun(on_other.clone()),
            ]
        );
        for _ in 0..3 {
            whole_frame(&ctx, &mut host.results_parts(), Vec::new());
        }
        let anchors: Vec<&WaveformPresentationKey> = host
            .results
            .results
            .session
            .document_markers
            .iter()
            .map(|marker| &marker.anchor)
            .collect();
        assert_eq!(anchors, [&on_expression, &on_other], "each keeps its curve");
    }
}
