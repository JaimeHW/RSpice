//! Saved views that reference their runs: large results save, reopen,
//! compare and refresh; a deleted or changed run is named and never drawn as
//! the original.

use std::collections::HashSet;

use rspice_results_ui::document_dialogs::ResultDocumentDialog;
use rspice_results_ui::document_dialogs::compare::CompareDraft;

use super::*;
use crate::results::visualization_document::{DocumentEdit, FollowedAnalysis, PaneDataBinding};
use crate::state::{
    AnalysisResult, AnalysisType, RetainedTrace, SimulationRunLifecycle, SimulationRunProvenance,
};
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use crate::workbench::documents::result_document::{create_document, document_edit};
use crate::workbench::state::{Workspace, WorkspaceDocumentId};

/// A finished transient run of `signals` signals of `points` samples each.
fn run(sequence: u64, signals: usize, points: usize, offset: f64) -> SimulationRun {
    let x = (0..points)
        .map(|sample| sample as f64 * 1.0e-9)
        .collect::<Vec<_>>();
    let traces = (0..signals)
        .map(|signal| {
            let y = (0..points)
                .map(|sample| ((sample % 1_000) as f64).mul_add(1.0e-3, signal as f64) + offset)
                .collect::<Vec<_>>();
            RetainedTrace::new(format!("V(n{signal})"), x.clone(), y, "#55aaff")
        })
        .collect();
    let mut run = SimulationRun::new(sequence);
    run.keep_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(traces),
    );
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .expect("legacy provenance");
    run.restore_lifecycle(SimulationRunLifecycle::Imported, 0.0)
        .expect("an imported lifecycle");
    run
}

fn host(runs: &[&SimulationRun]) -> ResultsTestHost {
    let mut state = ResultsTestHost::default();
    for run in runs {
        state.model.simulation.retained.runs.push((*run).clone());
    }
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state
}

/// Save the active run as a single-pane view, as New result document does.
fn save_view(state: &mut ResultsTestHost) -> ResultDocumentId {
    let mut parts = state.results_parts();
    create_document::open(&mut parts);
    parts.create_result_document.layout =
        rspice_results::document_creation::ResultDocumentLayout::SinglePane;
    create_document::commit(&mut parts).expect("the view is saved")
}

fn document(state: &ResultsTestHost, document_id: ResultDocumentId) -> VisualizationDocument {
    state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .expect("the project keeps the document")
        .clone()
}

fn pane_binding(document: &VisualizationDocument) -> PaneDataBinding {
    document.panes()[0].binding.expect("the pane reads a run")
}

/// Write the document out, read it back, and open its tab in Results in a
/// session holding `runs`, as choosing the document in the project does.
fn reopen(
    document: &VisualizationDocument,
    runs: &[&SimulationRun],
) -> (ResultsTestHost, ResultDocumentId, usize) {
    let json = serde_json::to_string(document).expect("the document writes out");
    let reopened: VisualizationDocument = serde_json::from_str(&json).expect("it reads back");
    let mut state = host(runs);
    let document_id = state
        .model
        .workspace
        .content
        .insert_visualization_document(reopened)
        .expect("the reopened document is kept");
    state.workbench.activate(Workspace::Results);
    assert!(
        super::super::activate(&mut state.results_parts(), document_id),
        "the document opens even when its runs are gone"
    );
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::VisualizationDocument(document_id));
    (state, document_id, json.len())
}

fn compare_with(state: &mut ResultsTestHost, baseline: &SimulationRun) {
    let mut parts = state.results_parts();
    *parts.result_document_dialog = Some(ResultDocumentDialog::Compare(CompareDraft {
        baseline: Some(baseline.dataset_id),
        signals: baseline.analyses[0]
            .waveforms
            .iter()
            .map(|waveform| waveform.name.clone())
            .collect(),
        ..CompareDraft::default()
    }));
    document_edit::commit_open_dialog(&mut parts);
    document_edit::compare::settle_comparison(&mut parts);
    let ran = matches!(
        parts.result_document_dialog.as_ref(),
        Some(ResultDocumentDialog::Compare(draft)) if draft.outcome.is_some()
    );
    assert!(ran, "the comparison ran: {:?}", state.prompt_text());
}

/// Advance a document onto a newer run of its analysis, as Latest tracking
/// does when a rerun completes.
fn refresh_onto(state: &mut ResultsTestHost, document_id: ResultDocumentId, newer: &SimulationRun) {
    let document = document(state, document_id);
    let previous = pane_binding(&document);
    let next = create_document::source_reference(
        newer,
        &newer.analyses[0],
        newer.dataset_content_digest(),
    )
    .expect("reference");
    let analysis_id = create_document::source_analysis_identity(newer, &newer.analyses[0]);
    state
        .model
        .workspace
        .content
        .transact_visualization_document(
            document_id,
            document.revision(),
            vec![DocumentEdit::FollowRun {
                next,
                analyses: vec![FollowedAnalysis {
                    read: previous,
                    next: analysis_id,
                }],
            }],
        )
        .expect("the document advances onto the newer run");
}

/// The whole round trip a saved view of a large result takes.
fn saves_reopens_compares_and_refreshes(signals: usize, points: usize) {
    let original = run(1, signals, points, 0.0);
    let baseline = run(2, signals, points, 1.0e-6);
    let newer = run(3, signals, points, 2.0e-6);
    let mut state = host(&[&original, &baseline, &newer]);

    let document_id = save_view(&mut state);
    let saved = document(&state, document_id);
    assert_eq!(saved.traces().len(), signals, "one trace per signal");
    assert_eq!(pane_binding(&saved).dataset.dataset_id, original.dataset_id);

    let (mut reopened, reopened_id, bytes) = reopen(&saved, &[&original, &baseline, &newer]);
    assert!(
        bytes < 64 * 1024,
        "{signals} x {points} samples saved as {bytes} bytes; the samples stay in the run"
    );
    assert!(unavailable_sources(reopened.results_reads(), reopened_id).is_empty());
    assert!(
        super::super::resolve_binding(
            reopened.results_reads(),
            pane_binding(&document(&reopened, reopened_id))
        )
        .is_ok(),
        "the reopened pane reads its run"
    );

    compare_with(&mut reopened, &baseline);
    let compared = document(&reopened, reopened_id);
    assert_eq!(compared.datasets().len(), 2);
    assert_eq!(compared.comparisons().len(), 1);

    refresh_onto(&mut reopened, reopened_id, &newer);
    let refreshed = document(&reopened, reopened_id);
    assert_eq!(
        pane_binding(&refreshed).dataset.dataset_id,
        newer.dataset_id
    );
    assert!(
        refreshed
            .traces()
            .iter()
            .all(|trace| trace.binding.dataset_id == newer.dataset_id)
    );
}

#[test]
fn a_view_of_twenty_signals_of_forty_thousand_points_saves_reopens_compares_and_refreshes() {
    saves_reopens_compares_and_refreshes(20, 40_000);
}

#[test]
fn a_view_of_one_signal_of_a_million_points_saves_reopens_compares_and_refreshes() {
    saves_reopens_compares_and_refreshes(1, 1_000_000);
}

#[test]
fn one_view_compares_three_runs() {
    let runs = [run(1, 3, 64, 0.0), run(2, 3, 64, 0.5), run(3, 3, 64, 1.0)];
    let mut state = host(&[&runs[0], &runs[1], &runs[2]]);
    let document_id = save_view(&mut state);
    compare_with(&mut state, &runs[1]);
    compare_with(&mut state, &runs[2]);
    let compared = document(&state, document_id);
    assert_eq!(compared.comparisons().len(), 2);
    let attached = compared
        .datasets()
        .iter()
        .map(|dataset| dataset.binding().dataset_id)
        .collect::<HashSet<_>>();
    assert_eq!(
        attached,
        runs.iter()
            .map(|run| run.dataset_id)
            .collect::<HashSet<_>>(),
        "the view holds a reference to each of the three runs"
    );
}

/// A difference from the baseline is kept with the view as its text and the
/// two runs it reads, by reference, never as samples.
#[test]
fn a_difference_from_the_baseline_is_kept_with_both_runs_it_reads() {
    let runs = [run(1, 2, 64, 0.0), run(2, 2, 64, 0.5)];
    let mut state = host(&[&runs[0], &runs[1]]);
    let document_id = save_view(&mut state);
    compare_with(&mut state, &runs[1]);
    // The difference is added inside the pane's frame, between its
    // projection and its capture, as the expression editor commits it.
    let pane = super::super::projection(state.results_reads(), document_id)
        .expect("the document projects")
        .pages[0]
        .panes[0]
        .clone();
    let viewer = super::super::super::ResultViewer::from_viewer_document_id(&pane.viewer_id)
        .expect("the pane names a Results viewer");
    super::super::project_pane_presentation(&mut state.results_parts(), &pane, viewer)
        .expect("the pane projects onto its strip");
    let text = "V(n0) - V(n0)@baseline";
    let key =
        super::super::super::AnalysisPresentationKey::new(runs[0].dataset_id, &runs[0].analyses[0]);
    state
        .results
        .results
        .add_expression_trace(&state.model.simulation, key, text.to_owned())
        .expect("the strip accepts the difference");
    super::super::capture_pane_presentation(&mut state.results_parts(), &pane, viewer);
    let saved = document(&state, document_id);
    let kept = saved
        .expression_traces()
        .iter()
        .find(|trace| trace.text == text)
        .expect("the view keeps the difference");
    let read: Vec<_> = kept
        .datasets
        .iter()
        .map(|binding| binding.dataset_id)
        .collect();
    assert_eq!(read, [runs[0].dataset_id, runs[1].dataset_id]);
}

#[test]
fn a_saved_views_runs_and_its_comparison_baseline_outlive_twenty_one_result_imports() {
    use crate::workbench::workflows::result_import_workflow::{
        commit_result_import_draft, stage_imported_result_dataset,
    };
    let viewed = run(1, 2, 16, 0.0);
    let baseline = run(2, 2, 16, 0.5);
    let unread = run(3, 2, 16, 1.0);
    let mut state = host(&[&viewed, &baseline, &unread]);
    state.platform.project_lifecycle.authority.open_session();
    save_view(&mut state);
    compare_with(&mut state, &baseline);

    for import in 0..21 {
        let csv = format!("time,V(out)\n0,{import}\n1,{import}\n");
        let mut parts = state.results_parts();
        stage_imported_result_dataset(&mut parts, "scope.csv", csv.as_bytes()).unwrap();
        commit_result_import_draft(&mut parts).unwrap();
    }

    let retained = |run: &SimulationRun| {
        state
            .model
            .simulation
            .retained
            .run_by_dataset_id(run.dataset_id)
            .is_some()
    };
    assert!(retained(&viewed), "the view's run is kept");
    assert!(retained(&baseline), "the comparison's baseline is kept");
    assert!(!retained(&unread), "a run no document reads is pruned");
}

#[test]
fn a_deleted_run_is_named_and_the_view_repoints_to_a_run_with_its_signals() {
    let original = run(1, 4, 32, 0.0);
    let other = run(2, 4, 32, 1.0);
    let unrelated = {
        let mut unrelated = run(3, 1, 32, 0.0);
        unrelated.analyses[0].waveforms[0].name = "I(unrelated)".to_owned();
        unrelated
    };
    let mut state = host(&[&original, &other, &unrelated]);
    let document_id = save_view(&mut state);
    let saved = document(&state, document_id);
    let pages = saved.pages().len();
    let traces = saved.traces().len();

    // Reopened where its run is gone, the view still opens and says so.
    let (reopened, reopened_id, _) = reopen(&saved, &[&other, &unrelated]);
    let gone = unavailable_sources(reopened.results_reads(), reopened_id);
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].problem, SourceProblem::Missing);

    state
        .model
        .simulation
        .retained
        .runs
        .retain(|run| run.dataset_id != original.dataset_id);
    let missing = unavailable_sources(state.results_reads(), document_id);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].problem, SourceProblem::Missing);
    assert_eq!(
        missing[0].reason(),
        format!(
            "{}, which this document reads, is no longer in the run history.",
            original.label
        )
    );
    assert_eq!(
        missing[0]
            .candidates
            .iter()
            .map(|(dataset_id, _)| *dataset_id)
            .collect::<Vec<_>>(),
        vec![other.dataset_id],
        "only a run with the same signals is offered"
    );
    // Drawn again, the banner reads the same answer; a run that arrives is
    // searched for.
    let again = unavailable_sources(state.results_reads(), document_id);
    assert!(std::sync::Arc::ptr_eq(&missing, &again), "searched once");
    let later = run(4, 4, 32, 2.0);
    state.model.simulation.retained.runs.insert(0, later);
    let offered = unavailable_sources(state.results_reads(), document_id);
    assert_eq!(offered[0].candidates.len(), 2);
    assert!(
        super::super::resolve_binding(state.results_reads(), pane_binding(&saved)).is_err(),
        "nothing else is drawn in the missing run's place"
    );

    repoint(
        &mut state.results_parts(),
        document_id,
        missing[0].binding,
        other.dataset_id,
    )
    .expect("the view reads the other run");
    let repointed = document(&state, document_id);
    assert_eq!(
        (repointed.pages().len(), repointed.traces().len()),
        (pages, traces)
    );
    assert_eq!(
        pane_binding(&repointed).dataset.dataset_id,
        other.dataset_id
    );
    assert!(unavailable_sources(state.results_reads(), document_id).is_empty());
    assert!(super::super::resolve_binding(state.results_reads(), pane_binding(&repointed)).is_ok());
}

#[test]
fn a_run_whose_results_changed_is_never_shown_as_the_original() {
    let original = run(1, 2, 32, 0.0);
    let mut state = host(&[&original]);
    let document_id = save_view(&mut state);
    let saved = document(&state, document_id);

    let changed = run(1, 2, 32, 0.25);
    let retained = &mut state.model.simulation.retained.runs[0];
    retained.analyses = changed.analyses.clone();
    let problems = unavailable_sources(state.results_reads(), document_id);
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].problem, SourceProblem::Changed);
    assert!(problems[0].reason().contains("no longer holds the results"));
    assert!(
        problems[0].candidates.is_empty(),
        "the changed run is not offered as itself"
    );
    assert!(
        super::super::resolve_binding(state.results_reads(), pane_binding(&saved))
            .unwrap_err()
            .contains("no longer match"),
    );
}

/// A run deleted from its row leaves the view that read it saying it was
/// deleted and can be restored, not that it is simply gone; restored, the
/// view reads it again.
#[test]
fn a_run_deleted_from_its_row_leaves_the_view_saying_it_can_be_restored() {
    use crate::workbench::docks::navigator::results_runs::{delete_run, restore_deleted_runs};
    let original = run(1, 2, 32, 0.0);
    let other = run(2, 2, 32, 1.0);
    let mut state = host(&[&original, &other]);
    let document_id = save_view(&mut state);

    let said = delete_run(&mut state.results_parts(), original.dataset_id).expect("deleted");
    assert_eq!(
        said,
        format!(
            "Deleted {}. Restore deleted runs brings it back until the project closes.",
            original.label
        )
    );
    let gone = unavailable_sources(state.results_reads(), document_id);
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].problem, SourceProblem::Deleted);
    assert_eq!(
        gone[0].reason(),
        format!(
            "{}, which this document reads, was deleted. Restore deleted runs brings it back \
             until the project closes.",
            original.label
        )
    );

    restore_deleted_runs(&mut state.results_parts()).expect("restored");
    assert!(
        unavailable_sources(state.results_reads(), document_id).is_empty(),
        "the restored run is the one the view was made from"
    );
}

/// A run a saved document reads is asked about, with the documents named,
/// before it goes; a run none reads goes at once.
#[test]
fn a_run_a_saved_document_reads_is_asked_about_before_it_goes() {
    use crate::workbench::docks::navigator::results_runs::ask_or_delete_run;
    let read = run(1, 2, 32, 0.0);
    let other = run(2, 2, 32, 1.0);
    let mut state = host(&[&read, &other]);
    let document_id = save_view(&mut state);
    let title = document(&state, document_id).title().to_owned();

    assert_eq!(
        ask_or_delete_run(&mut state.results_parts(), read.dataset_id),
        None
    );
    assert_eq!(state.model.simulation.retained.runs.len(), 2);
    assert_eq!(state.model.documents_reading(read.dataset_id), [title]);
    let question = state.results.clear_history.take().expect("the question");
    assert_eq!(question.run, Some(read.dataset_id));

    assert!(state.model.documents_reading(other.dataset_id).is_empty());
    ask_or_delete_run(&mut state.results_parts(), other.dataset_id)
        .expect("nothing to ask")
        .expect("deleted");
    assert_eq!(state.results.clear_history, None);
    assert_eq!(state.model.simulation.retained.runs.len(), 1);
}

/// Add pane offers what New result document does: the runs that finished, by
/// the name the data browser gives them, their sheets, the eye among them
/// without a fold of the record, and their signals. The pane plots the ones
/// ticked.
#[test]
fn a_pane_is_added_from_the_choices_a_new_document_has() {
    let kept = run(1, 3, 8, 0.0);
    let mut state = host(&[&kept]);
    let document_id = save_view(&mut state);
    let mut going = SimulationRun::new(2);
    going.keep_analysis(AnalysisResult::new(1, AnalysisType::Transient, "Transient"));
    going.lifecycle = SimulationRunLifecycle::Running;
    state.model.simulation.retained.runs.push(going);
    state.workbench.activate(Workspace::Results);
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::VisualizationDocument(document_id));

    create_document::open(&mut state.results_parts());
    let form = std::mem::take(&mut state.results.create_result_document);
    document_edit::open_add_pane(&mut state.results_parts());
    let Some(ResultDocumentDialog::AddPane(mut draft)) =
        state.results.result_document_dialog.take()
    else {
        panic!("Add pane opens its form");
    };
    {
        let offered = create_document::choices(state.results_reads(), &form);
        let choices = document_edit::add_pane_choices(state.results_reads(), &mut draft);
        assert_eq!(
            choices.datasets,
            [(kept.dataset_id, kept.name().to_owned())]
        );
        assert_eq!(choices.datasets, offered.runs);
        let titles: Vec<&String> = choices.viewers.iter().map(|(_, title)| title).collect();
        let theirs: Vec<&String> = offered.viewers.iter().map(|(_, title)| title).collect();
        assert_eq!(titles, theirs);
        assert!(
            choices
                .viewers
                .iter()
                .any(|(sheet, _)| *sheet == crate::workbench::ResultViewer::Eye)
        );
        assert!(draft.viewer.is_some());
        assert_eq!(choices.signals, ["V(n0)", "V(n1)", "V(n2)"]);
        assert_eq!(choices.signals, offered.signals);
        assert_eq!(choices.refusal, None);
    }
    draft.signals = vec!["V(n1)".to_owned()];
    state.results.result_document_dialog = Some(ResultDocumentDialog::AddPane(draft));
    document_edit::commit_open_dialog(&mut state.results_parts());

    let document = document(&state, document_id);
    let pane = document.panes().last().expect("the pane is added").id;
    let plotted: Vec<&str> = document
        .traces()
        .iter()
        .filter(|trace| trace.pane_id == pane)
        .map(|trace| trace.label.as_str())
        .collect();
    assert_eq!(plotted, ["V(n1)"]);
}
