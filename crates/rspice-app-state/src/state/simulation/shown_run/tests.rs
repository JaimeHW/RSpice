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

/// Analyses of one run, each solved at a point of its own: its temperature,
/// whether it is the nominal one, and its trial.
fn run_of_points(points: &[(AnalysisType, f64, bool, Option<u64>)]) -> Vec<AnalysisResult> {
    use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    use rspice_results::provenance::{
        AnalysisResultProvenance, AnalysisResultPvtPoint, AnalysisResultTrial,
    };
    points
        .iter()
        .zip(1..)
        .map(|((kind, temperature, nominal, trial), id)| {
            let point = AnalysisResultPvtPoint::new("", None, *temperature, None, *nominal)
                .expect("a point")
                .with_trial(trial.map(|number| AnalysisResultTrial { number, seed: 1 }));
            let provenance = AnalysisResultProvenance::new(
                AnalysisInstanceId::new(),
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([1; 32]),
                Vec::new(),
            )
            .expect("a source")
            .with_pvt_point(Some(point));
            AnalysisResult::new(id, *kind, format!("Analysis {id}")).with_provenance(provenance)
        })
        .collect()
}

/// What an output reading `expression` gave an analysis, or why it gave
/// nothing.
fn receipt(
    output: crate::product::SavedOutputId,
    expression: &str,
    read: Result<f64, &str>,
) -> rspice_results::saved_output::SavedOutputReceipt {
    use rspice_results::saved_output::{
        ComplexExpressionPolicy, SavedOutputDisplayIntent, SavedOutputKind,
        SavedOutputMaterializationStatus as Status, SavedOutputReceipt, ScalarOutputValue,
    };
    SavedOutputReceipt {
        scalar_unit: None,
        output_id: output,
        output_revision: crate::product::ObjectRevision::INITIAL,
        analysis_id: crate::product::AnalysisInstanceId::new(),
        contract_digest: crate::product::ContentDigest::from_bytes([3; 32]),
        name: "vmax".to_owned(),
        source_expression: expression.to_owned(),
        complex_policy: ComplexExpressionPolicy::default(),
        output_kind: SavedOutputKind::DerivedExpression,
        save: true,
        display_intent: SavedOutputDisplayIntent::default(),
        source_bindings: None,
        status: match read {
            Ok(value) => Status::Evaluated {
                value: ScalarOutputValue::new(value).expect("a number"),
            },
            Err(reason) => Status::Unavailable {
                reason: reason.to_owned(),
            },
        },
    }
}

/// An output is read at the nominal point, and is not decided where the
/// transient there was cut short of it.
#[test]
fn an_output_is_undecided_where_the_nominal_point_was_cut_short() {
    let output = crate::product::SavedOutputId::new();
    let mut state = SimulationState::default();
    let run = state.start_imported_run().expect("a run starts");
    let points = [
        (AnalysisType::Transient, 125.0, false, None),
        (AnalysisType::Transient, 27.0, true, None),
    ];
    for (mut analysis, value) in run_of_points(&points).into_iter().zip([1.0, 2.0]) {
        analysis
            .saved_output_receipts
            .push(receipt(output, "max(V(out))", Ok(value)));
        run.add_analysis(analysis);
    }
    let read = |state: &SimulationState| {
        let run = &state.retained.runs[0];
        let nominal = state.nominal_scalar_output(run, output).expect("a value");
        (nominal.receipt.value().unwrap().value(), nominal.open)
    };
    assert_eq!(read(&state), (2.0, None));

    let cut = rspice_results::cut_short::CutShort {
        last_time: 1.2e-3,
        stop_time: 5e-3,
        measurements: Vec::new(),
        assertions: Vec::new(),
    };
    state.retained.runs[0].analyses[0].checks.cut_short = Some(cut.clone());
    assert_eq!(read(&state), (2.0, None), "another point was cut short");
    state.retained.runs[0].analyses[1].checks.cut_short = Some(cut.clone());
    assert_eq!(read(&state), (2.0, Some(cut.reason())));
}

/// A nominal point that did not solve leaves an output without a value;
/// another point's is not shown in its place.
#[test]
fn an_output_the_nominal_point_could_not_give_reads_no_other_point() {
    let output = crate::product::SavedOutputId::new();
    let mut state = SimulationState::default();
    let run = state.start_imported_run().expect("a run starts");
    let corner = (AnalysisType::Transient, 125.0, false, None);
    let nominal = (AnalysisType::Transient, 27.0, true, None);
    let given = [Ok(1.0), Err("The circuit did not converge")];
    for (mut analysis, read) in run_of_points(&[corner, nominal]).into_iter().zip(given) {
        analysis
            .saved_output_receipts
            .push(receipt(output, "max(V(out))", read));
        run.add_analysis(analysis);
    }
    let run = &state.retained.runs[0];
    assert!(state.nominal_scalar_output(run, output).is_none());
    let read = state.nominal_output_receipts(run, output);
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].1.value(), None);

    // A run that did not solve the nominal point reads its first point.
    state.retained.runs[0].analyses.pop();
    let run = &state.retained.runs[0];
    let first = state.nominal_scalar_output(run, output).expect("a value");
    assert_eq!(first.receipt.value().unwrap().value(), 1.0);
}

/// A run whose first points are a corner and a trial is shown at its nominal
/// point once it is over; one of its analyses picked as it went stays shown.
#[test]
fn a_finished_run_is_shown_at_its_nominal_point() {
    let points = [
        (AnalysisType::DcOp, 27.0, false, Some(17)),
        (AnalysisType::DcOp, 125.0, false, None),
        (AnalysisType::DcOp, 27.0, true, None),
    ];
    for (picked, after) in [(None, 2), (Some(1), 1)] {
        let mut state = SimulationState::default();
        let run = state.start_imported_run().expect("a run starts");
        let (id, sequence) = (run.run_id, run.id);
        state.show_made_run(id);
        for analysis in run_of_points(&points) {
            state.retained.runs[0].add_analysis(analysis);
            state.refresh_run_samples(sequence);
        }
        assert_eq!(shown(&state), (Some(id), Some(0)), "the first as it goes");
        if let Some(picked) = picked {
            assert!(state.select_analysis(picked));
        }
        state.complete_run();
        assert_eq!(shown(&state), (Some(id), Some(after)));
    }
}

/// A run opened by the reader before it solved its nominal point goes to that
/// point once it is over, as one shown from its start does.
#[test]
fn a_run_opened_as_it_goes_ends_at_its_nominal_point() {
    let points = [
        (AnalysisType::DcOp, 125.0, false, None),
        (AnalysisType::DcOp, 27.0, true, None),
    ];
    let (mut state, ids) = history(&[1]);
    let run = state.start_imported_run().expect("a run starts");
    run.lifecycle = SimulationRunLifecycle::Running;
    let (id, sequence) = (run.run_id, run.id);
    assert!(state.select_run(1));
    assert_eq!(shown(&state), (Some(ids[0]), Some(0)));

    let mut solved = run_of_points(&points).into_iter();
    state.retained.runs[0].add_analysis(solved.next().unwrap());
    assert!(!state.refresh_run_samples(sequence));
    assert!(state.select_run(0));
    assert_eq!(shown(&state), (Some(id), Some(0)));
    state.retained.runs[0].add_analysis(solved.next().unwrap());
    assert!(state.refresh_run_samples(sequence));
    assert!(state.settle_on_the_nominal_point());
    assert_eq!(shown(&state), (Some(id), Some(1)));
    assert!(!state.settle_on_the_nominal_point());
}

/// What the drawing reads beside the analysis shown was solved at its point,
/// then at the nominal one, then anywhere.
#[test]
fn a_value_beside_the_analysis_shown_is_read_at_its_point() {
    let mut state = SimulationState::default();
    let run = state.start_imported_run().expect("a run starts");
    for analysis in run_of_points(&[
        (AnalysisType::DcOp, 125.0, false, None),
        (AnalysisType::Transient, 125.0, false, None),
        (AnalysisType::DcOp, 27.0, true, None),
        (AnalysisType::Transient, 27.0, true, None),
        (AnalysisType::Ac, -40.0, false, None),
    ]) {
        run.add_analysis(analysis);
    }
    assert!(state.select_run(0));
    assert_eq!(state.view.active_analysis_idx, Some(2), "the nominal point");

    let beside = |state: &mut SimulationState, shown: usize, kind: AnalysisType| {
        assert!(state.select_analysis(shown));
        state.index_beside_the_analysis_shown(|analysis| analysis.analysis_type == kind)
    };
    assert_eq!(beside(&mut state, 1, AnalysisType::DcOp), Some(0));
    assert_eq!(beside(&mut state, 3, AnalysisType::DcOp), Some(2));
    assert_eq!(beside(&mut state, 4, AnalysisType::DcOp), Some(2));
    assert_eq!(beside(&mut state, 0, AnalysisType::Ac), Some(4));
    assert_eq!(beside(&mut state, 0, AnalysisType::Noise), None);

    // Each point is listed once, and picking one shows it.
    let points = state.points_of_the_run_shown();
    let run = state.active_run().expect("the run shown");
    let names: Vec<_> = points
        .iter()
        .map(|(at, point)| (*at, point_name(run, point)))
        .collect();
    assert_eq!(
        names,
        [
            (0, "125 \u{b0}C".to_owned()),
            (2, "27 \u{b0}C (nominal)".to_owned()),
            (4, "-40 \u{b0}C".to_owned()),
        ]
    );
    assert!(state.select_point_of(2));
    let run = state.active_run().expect("the run shown");
    let shown = state
        .point_shown_of_several()
        .map(|point| point_name(run, point));
    assert_eq!(shown.as_deref(), Some("27 \u{b0}C (nominal)"));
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
