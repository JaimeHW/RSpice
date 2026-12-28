//! Which run is shown as runs start, end, and are dropped from the history.

use super::*;
use crate::state::AnalysisType;

/// Runs of `analyses` analyses each, the oldest first in `analyses` and the
/// newest first in the history, as the store keeps them.
fn history(analyses: &[usize]) -> (SimulationState, Vec<RunId>) {
    let mut state = SimulationState::default();
    let mut ids = Vec::new();
    for count in analyses {
        let run = state.start_imported_run().expect("a run is added");
        for id in 1..=*count {
            run.add_analysis(AnalysisResult::new(
                id as u64,
                AnalysisType::DcOp,
                format!("Analysis {id}"),
            ));
        }
        ids.push(run.run_id);
    }
    (state, ids)
}

fn shown(state: &SimulationState) -> (Option<RunId>, Option<usize>) {
    (state.view.shown.run(), state.view.active_analysis_idx)
}

/// A window or a document already on its run asks for it on every frame, and
/// so does one on a run that has written nothing yet.
#[test]
fn showing_the_run_shown_changes_nothing() {
    let (mut state, ids) = history(&[2, 0]);
    assert!(state.select_run(1));
    assert!(state.select_analysis(1));
    let version = state.view.data_version;
    assert!(state.select_run(1));
    assert!(state.select_run_analysis(1, 1));
    assert_eq!(shown(&state), (Some(ids[0]), Some(1)));
    assert_eq!(state.view.data_version, version);

    assert!(state.select_run(0));
    assert_eq!(shown(&state), (Some(ids[1]), None));
    let version = state.view.data_version;
    assert!(state.select_run(0));
    assert_eq!(state.view.data_version, version);
}

/// Going back to a run goes back to the analysis it was on, whatever took its
/// place: a pick, or a run that started.
#[test]
fn a_run_shown_again_is_on_the_analysis_it_was_left_on() {
    let (mut state, ids) = history(&[3, 2]);
    assert!(state.select_run_analysis(1, 2));
    assert!(state.select_run(0));
    assert_eq!(shown(&state), (Some(ids[1]), Some(0)));
    assert!(state.select_run(1));
    assert_eq!(shown(&state), (Some(ids[0]), Some(2)));

    let started = state.start_imported_run().expect("a run starts").run_id;
    assert_eq!(shown(&state), (Some(started), None));
    assert!(state.select_run_by_sequence(1));
    assert_eq!(shown(&state), (Some(ids[0]), Some(2)));
}

/// Runs deleted and put back move the others along the history. The run
/// shown stays the run shown, and only when it went itself does the newest
/// kept take its place.
#[test]
fn runs_that_leave_and_return_never_take_the_place_of_the_one_shown() {
    let (mut state, ids) = history(&[2, 1, 1, 1]);
    assert!(state.select_run_analysis(3, 1));
    assert_eq!(
        state.delete_runs(|run| ![ids[1], ids[3]].contains(&run.run_id)),
        2
    );
    assert_eq!(shown(&state), (Some(ids[0]), Some(1)));
    assert_eq!(state.active_run_index(), Some(1));
    assert_eq!(state.restore_deleted_runs(), 2);
    assert_eq!(shown(&state), (Some(ids[0]), Some(1)));
    assert_eq!(state.active_run_index(), Some(3));

    assert_eq!(state.delete_runs(|run| run.run_id != ids[0]), 1);
    assert_eq!(shown(&state), (Some(ids[3]), Some(0)));
}

/// A saved document reads its own run over the reader's, which a run made
/// meanwhile takes the place of, and which is shown again, on its analysis,
/// once the document is left. A project keeps the reader's.
#[test]
fn a_document_reads_its_run_over_the_one_the_reader_shows() {
    let (mut state, ids) = history(&[1, 3]);
    assert!(state.select_run_analysis(0, 2));
    let of_the_reader = |state: &SimulationState| {
        (
            state.reader_run().map(|run| run.run_id),
            state.reader_analysis().map(|analysis| analysis.id),
        )
    };
    assert!(state.read_for_document(1, 0));
    assert!(state.read_for_document(0, 0));
    assert!(state.read_for_document(1, 0));
    assert_eq!(shown(&state), (Some(ids[0]), Some(0)));
    assert_eq!(of_the_reader(&state), (Some(ids[1]), Some(3)));

    let made = state.start_imported_run().expect("a run starts").run_id;
    assert_eq!(shown(&state), (Some(ids[0]), Some(0)));
    assert_eq!(of_the_reader(&state), (Some(made), None));

    assert!(state.select_run_by_sequence(2));
    assert_eq!(shown(&state), (Some(ids[1]), Some(2)));
    let version = state.view.data_version;
    state.leave_document();
    assert_eq!(shown(&state), (Some(ids[1]), Some(2)));
    assert_eq!(state.view.data_version, version);

    assert!(state.read_for_document(2, 0));
    state.leave_document();
    assert_eq!(shown(&state), (Some(ids[1]), Some(2)));
}

/// A limit on kept runs drops the oldest run nobody looks at.
#[test]
fn no_limit_drops_the_run_on_screen() {
    let (mut state, ids) = history(&[1, 1, 1]);
    assert!(state.select_run(2));
    state.retained.retained_dataset_limit = Some(2);
    state.prune_runs_outside_tests();
    let kept: Vec<_> = state.retained.runs.iter().map(|run| run.run_id).collect();
    assert_eq!(kept, [ids[2], ids[0]]);
    assert_eq!(shown(&state), (Some(ids[0]), Some(0)));
}
