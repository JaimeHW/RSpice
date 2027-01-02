//! A marker the view cannot hold puts nothing on it, and an edit of a marker
//! the view no longer holds fails.

use super::*;
use crate::results::visualization_document::DocumentEdit;

fn view_markers(state: &ResultsTestHost) -> usize {
    state
        .working_view()
        .expect("the shown run's working view")
        .markers()
        .len()
}

#[test]
fn a_frame_with_nothing_changed_puts_no_marker_back() {
    let mut state = transient_state();
    state.quick_frame();
    state.place_marker("V(out)", 0.5).expect("a marker");
    state.quick_frame();
    let drawn = &state.results.results.session.document_markers;
    assert_eq!(drawn.len(), 1, "the view's marker is drawn");
    let held = drawn.as_ptr();
    for _ in 0..3 {
        state.quick_frame();
    }
    let drawn = &state.results.results.session.document_markers;
    assert_eq!(drawn.len(), 1, "the marker is still drawn");
    // Put back, the markers would be a new list.
    assert_eq!(
        drawn.as_ptr(),
        held,
        "frames that change nothing leave the drawn markers alone"
    );
}

/// Two windows over one run draw its view in turn, each on its own sheet. A
/// marker on a signal taken off the plot has a curve on neither, and is
/// looked for once on each, not on every frame.
#[test]
fn a_marker_without_a_curve_is_looked_for_once_on_each_sheet() {
    let signal = |name: &str| RetainedTrace::new(name, vec![0.0, 1.0], vec![0.0, 1.0], "#ffbd2e");
    let mut state = state_with_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![signal("V(out)"), signal("V(in)")]),
    );
    state.quick_frame();
    state.place_marker("V(out)", 0.5).expect("a marker");
    state.place_marker("V(in)", 0.5).expect("a marker");
    let view = state.working_view().expect("the run has a view");
    let (id, revision, pane_id) = (view.id(), view.revision(), view.panes()[0].id);
    let take_off = DocumentEdit::SetSignalsPlotted {
        pane_id,
        signals: vec!["V(in)".to_owned()],
        plotted: false,
    };
    view_edits::apply(&mut state.results_parts(), id, revision, vec![take_off])
        .expect("the view takes the signal off");
    let mut draw = |sheet: ResultViewer| {
        state.results.results.session.viewer = sheet;
        state.quick_frame();
        let session = &state.results.results.session;
        assert_eq!(session.viewer, sheet);
        assert_eq!(session.document_markers.len(), 1, "V(out) keeps its marker");
        session.document_markers.as_ptr()
    };
    draw(ResultViewer::Waves);
    let drawn = draw(ResultViewer::Table);
    // Drawn from the view again, the markers would be a new list.
    for _ in 0..2 {
        assert_eq!(draw(ResultViewer::Waves), drawn);
        assert_eq!(draw(ResultViewer::Table), drawn);
    }
}

#[test]
fn an_invalid_placement_puts_nothing_on_the_view() {
    let mut state = transient_state();
    state.quick_frame();
    let analysis = active_analysis_key(&state);
    let samples = vec![0.0, 1.0].into();
    let place = |state: &mut ResultsTestHost, anchor: AnalysisPresentationKey, x: f64| {
        place_marker(
            &mut state.results_parts(),
            MarkerPlacement {
                analysis,
                anchor: marker_anchor_for(anchor, "V(out)"),
                trace_name: "V(out)".to_owned(),
                x,
                samples: &samples,
            },
        )
    };
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(place(&mut state, analysis, x), None);
    }
    let other = crate::state::AnalysisResult::new(2, AnalysisType::Ac, "AC");
    let other = AnalysisPresentationKey::new(analysis.dataset_id(), &other);
    assert_eq!(
        place(&mut state, other, 0.75),
        None,
        "a marker of one analysis stands on no curve of another"
    );
    assert_eq!(view_markers(&state), 0);
    assert!(state.results.results.session.document_markers.is_empty());

    assert!(place(&mut state, analysis, 0.75).is_some());
    assert_eq!(view_markers(&state), 1);
}

#[test]
fn an_edit_cannot_succeed_after_its_marker_has_been_removed() {
    let mut state = transient_state();
    state.quick_frame();
    let marker = state.place_marker("V(out)", 0.5).expect("a marker");
    remove_marker(&mut state.results_parts(), marker);
    assert!(
        commit_marker_edit(
            &mut state.results_parts(),
            marker,
            "Later edit",
            MarkerKind::Peak(Default::default())
        )
        .is_err()
    );
    assert_eq!(view_markers(&state), 0);
}
