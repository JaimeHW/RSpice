//! An expression plotted on a strip none of whose signals is on the plot.

use super::cursors::{texts, whole_frame};
use super::lanes::{strip, theme_context};
use super::*;
use crate::state::{AnalysisResult, AnalysisType, RetainedTrace};

const TIMES: [f64; 3] = [0.0, 1.0e-3, 4.0e-3];

/// A transient of `V(in)` and `V(out)`, neither of them on the plot, with
/// `text` plotted on its strip.
fn host_plotting(text: &str) -> ResultsTestHost {
    let mut host = ResultsTestHost::default();
    let signal = |name: &str, values: [f64; 3]| {
        let mut trace =
            RetainedTrace::new(name, TIMES.to_vec(), values.to_vec(), "#fff").with_unit("V");
        trace.visible = false;
        trace
    };
    let run = host.model.simulation.start_run();
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            signal("V(in)", [1.0, 2.0, 3.0]),
            signal("V(out)", [0.5, 1.0, 1.0]),
        ]),
    );
    run.lifecycle = rspice_results::run::SimulationRunLifecycle::Completed;
    let key = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    host.model.simulation.complete_run();
    // The run is on screen before the reader types an expression over it.
    host.quick_frame();
    host.results
        .results
        .add_expression_trace(&host.model.simulation, key, text.to_owned())
        .expect("the strip takes the expression");
    host
}

/// An expression is drawn by itself, over the time its signals run, on the
/// sheet and on a page of it.
#[test]
fn an_expression_is_plotted_with_no_signal_beside_it() {
    let mut host = host_plotting("V(in)-V(out)");
    let ctx = theme_context();
    let mut shapes = Vec::new();
    for _ in 0..3 {
        shapes = whole_frame(&ctx, &mut host.results_parts(), Vec::new());
    }
    let words = texts(&shapes);
    assert!(
        !words.iter().any(|text| text.contains("Nothing plotted")),
        "{words:?}"
    );
    let models = strip(&mut host);
    assert!(models[0].traces.is_empty());
    assert_eq!(models[0].x_range, Some((0.0, 4.0e-3)));

    let page = super::super::drawn::drawn_strips(host.results_parts().results_reads())
        .expect("the page is ready");
    let curves: Vec<_> = page
        .iter()
        .flat_map(|strip| &strip.panes)
        .flat_map(|pane| &pane.axes)
        .flat_map(|axis| &axis.curves)
        .map(|curve| curve.y.read_whole().unwrap().to_vec())
        .collect();
    assert_eq!(curves, [[0.5, 1.0, 2.0]]);
}

/// Where the only expression plotted cannot be calculated, the strip says
/// which it is and why.
#[test]
fn a_strip_says_why_its_only_expression_has_no_curve() {
    let mut host = host_plotting("V(in)-V(gone)");
    let ctx = theme_context();
    let mut shapes = Vec::new();
    for _ in 0..3 {
        shapes = whole_frame(&ctx, &mut host.results_parts(), Vec::new());
    }
    let words = texts(&shapes);
    assert!(
        words
            .iter()
            .any(|text| text == "V(in)-V(gone) could not be calculated"),
        "{words:?}"
    );
    assert!(
        words
            .iter()
            .any(|text| text.contains("V(gone)") && !text.starts_with("V(in)")),
        "it gives the reason: {words:?}"
    );
}
