//! A saved document on Latest over the runs of one test.

use super::super::super::ResultsTestHost;
use super::super::super::test_fixtures::{analysis, completed_prepared_run, digest};
use super::*;
use crate::product::{AnalysisInstanceId, DerivedAnalysisIdentity};
use crate::results::visualization_document::{
    NewPane, PaneKind, PanePlacement, ResultDocumentTracking, WorkingPane,
};
use crate::state::{
    AnalysisResult, AnalysisResultProvenance, AnalysisResultPvtPoint, AnalysisResultSourceDomain,
    AnalysisType,
};

/// The solve of `authored` at `celsius`, which the run set calls `role`.
fn solve(
    authored: AnalysisInstanceId,
    kind: AnalysisType,
    label: &str,
    role: &str,
    celsius: f64,
) -> AnalysisResult {
    let execution = DerivedAnalysisIdentity::new(authored, role)
        .expect("a derived identity")
        .instance_id();
    let point =
        AnalysisResultPvtPoint::new("", None, celsius, None, celsius == 27.0).expect("a run point");
    let mut solved = analysis(kind, 1, 4).with_provenance(
        AnalysisResultProvenance::new_with_authored_source_domain(
            AnalysisResultSourceDomain::SimulationPlan,
            execution,
            authored,
            ObjectRevision::INITIAL,
            digest(0x51),
            Vec::new(),
        )
        .expect("analysis provenance")
        .with_pvt_point(Some(point)),
    );
    solved.label = label.to_owned();
    solved
}

/// A test with a transient and an AC sweep.
#[derive(Clone, Copy)]
struct Test {
    plan_id: SimulationPlanId,
    tran: AnalysisInstanceId,
    ac: AnalysisInstanceId,
}

impl Test {
    fn new() -> Self {
        Self {
            plan_id: SimulationPlanId::new(),
            tran: AnalysisInstanceId::new(),
            ac: AnalysisInstanceId::new(),
        }
    }

    fn tran(self) -> AnalysisResult {
        solve(self.tran, AnalysisType::Transient, "Transient", "one", 27.0)
    }

    fn ac(self) -> AnalysisResult {
        solve(self.ac, AnalysisType::Ac, "AC sweep", "one", 27.0)
    }

    /// The transient at each temperature, the points named after `set`.
    fn corners(self, set: &str, celsius: &[f64]) -> Vec<AnalysisResult> {
        celsius
            .iter()
            .enumerate()
            .map(|(place, celsius)| {
                solve(
                    self.tran,
                    AnalysisType::Transient,
                    "Transient",
                    &format!("{set}/{place}"),
                    *celsius,
                )
            })
            .collect()
    }

    /// A completed run of the test, its `number`th, that found `analyses`.
    fn run(self, number: u64, analyses: Vec<AnalysisResult>) -> SimulationRun {
        let mut run = completed_prepared_run(self.plan_id, ObjectRevision::INITIAL, digest(0x52));
        run.id = number;
        run.label = format!("Run {number}");
        for (id, mut analysis) in (1..).zip(analyses) {
            analysis.id = id;
            run.add_analysis(analysis);
        }
        run
    }
}

/// Save a document on Latest with a pane, named by its title, over each of
/// `panes` of `run`; the document is named by them all.
fn save(
    state: &mut ResultsTestHost,
    test: Test,
    run: &SimulationRun,
    panes: &[(&str, usize)],
) -> ResultDocumentId {
    let source = WorkingViewSource::of(run);
    let reference = working_view::run_reference(run, run.dataset_content_digest())
        .expect("the run can be named");
    let titles: Vec<&str> = panes.iter().map(|(title, _)| *title).collect();
    let panes = panes
        .iter()
        .map(|(title, index)| WorkingPane {
            title: (*title).to_owned(),
            kind: PaneKind::Cartesian,
            viewer_id: "viewer-waveform".to_owned(),
            analysis_id: source_analysis_identity(run, &run.analyses[*index]),
            plotted: vec!["V(out)".to_owned()],
        })
        .collect();
    let tracking =
        ResultDocumentTracking::for_plan(ResultDocumentTrackingMode::Latest, test.plan_id);
    let saved = VisualizationDocument::new_working_view(source, reference, tracking, panes)
        .and_then(|view| view.saved_copy(&titles.join(" and ")))
        .expect("the document is made");
    state
        .model
        .workspace
        .content
        .insert_visualization_document(saved)
        .expect("the project keeps the document")
}

/// The run each pane of `document_id` reads and the place of its analysis in
/// it, the panes in their order. Each trace reads what its pane does.
fn shown(state: &ResultsTestHost, document_id: ResultDocumentId) -> Vec<(u64, usize)> {
    let document = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .expect("the project keeps the document");
    document
        .panes()
        .iter()
        .map(|pane| {
            let read = pane.binding.expect("the pane reads a run");
            for trace in document.traces() {
                if trace.pane_id == pane.id {
                    assert_eq!(trace.binding, read.dataset);
                    assert_eq!(trace.source_analysis(), Some(read.analysis_id));
                }
            }
            let run = retained_run(&state.model, read.dataset.dataset_id).expect("the run is kept");
            let place = run
                .analyses
                .iter()
                .position(|analysis| source_analysis_identity(run, analysis) == read.analysis_id);
            (run.id, place.expect("the run holds the analysis"))
        })
        .collect()
}

fn follow(state: &mut ResultsTestHost, document_id: ResultDocumentId) -> LatestBinding {
    refresh_latest_binding(&mut state.results_parts(), document_id)
}

/// Finish `run` in `state`, whose history lists the newest first.
fn finish(state: &mut ResultsTestHost, run: SimulationRun) {
    state.model.simulation.retained.runs.insert(0, run);
}

#[test]
fn each_pane_of_a_document_over_two_analyses_follows_the_test() {
    let test = Test::new();
    let first = test.run(1, vec![test.tran(), test.ac()]);
    let mut state = ResultsTestHost::default();
    let document = save(&mut state, test, &first, &[("Time", 0), ("Frequency", 1)]);
    finish(&mut state, first);
    assert_eq!(follow(&mut state, document), LatestBinding::Current);
    assert_eq!(shown(&state, document), [(1, 0), (1, 1)]);

    // The analyses were put in another order before the test ran again.
    finish(&mut state, test.run(2, vec![test.ac(), test.tran()]));
    assert_eq!(follow(&mut state, document), LatestBinding::Current);
    assert_eq!(shown(&state, document), [(2, 1), (2, 0)]);

    // A run that was stopped, or is another test's, is not followed.
    let mut stopped = test.run(3, vec![test.tran(), test.ac()]);
    stopped.lifecycle = SimulationRunLifecycle::Aborted;
    finish(&mut state, stopped);
    let other = Test::new();
    finish(&mut state, other.run(4, vec![other.tran(), other.ac()]));
    assert_eq!(follow(&mut state, document), LatestBinding::Current);
    assert_eq!(shown(&state, document), [(2, 1), (2, 0)]);
}

#[test]
fn a_pane_over_one_corner_follows_that_corner() {
    let test = Test::new();
    let first = test.run(1, test.corners("a", &[-40.0, 27.0, 125.0]));
    let mut state = ResultsTestHost::default();
    let document = save(&mut state, test, &first, &[("Hot", 2), ("Cold", 0)]);
    finish(&mut state, first);

    // A corner in front gives every point another place and identity.
    finish(
        &mut state,
        test.run(2, test.corners("b", &[-55.0, -40.0, 27.0, 125.0])),
    );
    assert_eq!(follow(&mut state, document), LatestBinding::Current);
    assert_eq!(shown(&state, document), [(2, 3), (2, 1)]);

    // The next run leaves the hot corner out: its pane stays and says so.
    finish(&mut state, test.run(3, test.corners("c", &[-40.0, 27.0])));
    assert_eq!(
        follow(&mut state, document),
        LatestBinding::Behind(
            "Run 3 has no result of this analysis at 125 \u{b0}C. Hot still shows Run 2."
                .to_owned()
        )
    );
    assert_eq!(shown(&state, document), [(2, 3), (3, 0)]);
}

#[test]
fn a_pane_whose_analysis_failed_or_was_not_run_names_the_run_it_shows() {
    let test = Test::new();
    let first = test.run(1, vec![test.tran(), test.ac()]);
    let mut state = ResultsTestHost::default();
    let both = save(&mut state, test, &first, &[("Time", 0), ("Frequency", 1)]);
    let response = save(&mut state, test, &first, &[("Frequency", 1)]);
    finish(&mut state, first);

    let mut failed = test.ac();
    failed.success = false;
    finish(&mut state, test.run(2, vec![test.tran(), failed]));
    assert_eq!(
        follow(&mut state, both),
        LatestBinding::Behind("AC sweep failed in Run 2. Frequency still shows Run 1.".to_owned())
    );
    assert_eq!(shown(&state, both), [(2, 0), (1, 1)]);
    assert_eq!(
        follow(&mut state, response),
        LatestBinding::Behind(
            "AC sweep failed in Run 2. This document still shows Run 1.".to_owned()
        )
    );

    finish(&mut state, test.run(3, vec![test.tran()]));
    assert_eq!(
        follow(&mut state, both),
        LatestBinding::Behind(
            "Run 3 has no result of AC sweep. Frequency still shows Run 1.".to_owned()
        )
    );
    assert_eq!(shown(&state, both), [(3, 0), (1, 1)]);

    // Once a run has it again, nothing is behind.
    finish(&mut state, test.run(4, vec![test.tran(), test.ac()]));
    assert_eq!(follow(&mut state, both), LatestBinding::Current);
    assert_eq!(shown(&state, both), [(4, 0), (4, 1)]);
    assert_eq!(follow(&mut state, response), LatestBinding::Current);
    assert_eq!(shown(&state, response), [(4, 1)]);
}

#[test]
fn a_document_that_compares_two_runs_moves_the_later_one_alone() {
    let test = Test::new();
    let first = test.run(1, vec![test.tran()]);
    let second = test.run(2, vec![test.tran()]);
    let mut state = ResultsTestHost::default();
    let document = save(&mut state, test, &second, &[("Now", 0)]);
    let reference = working_view::run_reference(&first, first.dataset_content_digest())
        .expect("the run can be named");
    let content = &mut state.model.workspace.content;
    let held = content
        .visualization_document(document)
        .expect("the project keeps the document");
    let (page_id, anchor_pane_id) = (held.pages()[0].id, held.panes()[0].id);
    let revision = held.revision();
    let before = NewPane {
        page_id,
        title: "Before".to_owned(),
        kind: PaneKind::Cartesian,
        viewer_id: "viewer-waveform".to_owned(),
        binding: Some(PaneDataBinding {
            analysis_id: source_analysis_identity(&first, &first.analyses[0]),
            dataset: reference.binding(),
        }),
        placement: PanePlacement::Below { anchor_pane_id },
        plotted: vec!["V(out)".to_owned()],
    };
    content
        .transact_visualization_document(
            document,
            revision,
            vec![
                DocumentEdit::AttachDataset(reference),
                DocumentEdit::AddBoundPane(before),
            ],
        )
        .expect("the earlier run is drawn below");
    finish(&mut state, first);
    finish(&mut state, second);
    assert_eq!(follow(&mut state, document), LatestBinding::Current);
    assert_eq!(shown(&state, document), [(2, 0), (1, 0)]);

    finish(&mut state, test.run(3, vec![test.tran()]));
    assert_eq!(follow(&mut state, document), LatestBinding::Current);
    assert_eq!(shown(&state, document), [(3, 0), (1, 0)]);
}
