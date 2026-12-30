//! Result-cache correctness through the real project snapshot and dirty paths.

use super::*;
use rspice_app_results::workbench::documents::result_document::frame_work::{
    DatasetWalk, WorkCounts,
};
use rspice_app_state::state::{
    ExecutedDeck, ExecutedDeckArchive, ExecutedDeckPoint, SimulationState,
};

fn deck(text: &str) -> ExecutedDeck {
    ExecutedDeck {
        run_id: 1,
        points: vec![ExecutedDeckPoint::new("Tran", text, Vec::new())],
    }
}

#[test]
fn unchanged_dirty_queries_do_not_rebuild_validate_or_hash_retained_results() {
    for samples in [2, 100_000] {
        let (mut state, _) = super::durable_content::retained_results();
        state.model.simulation.retained.runs[0].analyses[0].waveforms =
            vec![rspice_app_state::state::RetainedTrace::new(
                "V(out)",
                (0..samples).map(|n| n as f64).collect::<Vec<_>>(),
                vec![1.0; samples],
                "#ffffff",
            )];
        let baseline = snapshot(&state).unwrap();
        state
            .platform
            .project_lifecycle
            .accept_project(baseline, None);
        assert!(!has_unsaved_changes(&state));
        let work = WorkCounts::reset();
        registry::RESULT_FINGERPRINT_PASSES.with(|passes| passes.set(0));
        for _ in 0..3 {
            assert!(!has_unsaved_changes(&state));
            assert!(!active_document_is_dirty(&state));
            assert_eq!(dirty_document_count(&state), 0);
            refresh_registry(&mut state).unwrap();
        }
        assert_eq!(
            work.since().get(DatasetWalk::DatasetDigest),
            0,
            "{samples} samples: unchanged queries rebuilt or revalidated a dataset"
        );
        assert_eq!(work.since().get(DatasetWalk::EvidenceValidation), 0);
        assert_eq!(
            registry::RESULT_FINGERPRINT_PASSES.with(std::cell::Cell::get),
            0,
            "{samples} samples: unchanged queries serialized and hashed retained results"
        );
        let mut oracle = snapshot(&state).unwrap();
        oracle.file.simulation_results =
            rspice_app_services::io::capture_simulation_results(&state.model.simulation);
        assert_eq!(
            state
                .platform
                .project_lifecycle
                .authority
                .working_fingerprints(
                    &capture_snapshot(&state, SnapshotContent::Current)
                        .unwrap()
                        .file
                )
                .unwrap()
                .content_digest(),
            registry::content_digest(&oracle.file).unwrap()
        );
    }
}

#[test]
fn every_persisted_result_input_invalidates_the_snapshot_and_matches_fresh_capture() {
    let (mut base, _) = super::durable_content::retained_results();
    let mut second_analysis = base.model.simulation.retained.runs[0].analyses[0].clone();
    second_analysis.id = 2;
    second_analysis.label = "Second".to_owned();
    base.model.simulation.retained.runs[0]
        .analyses
        .push(second_analysis);
    let (other, _) = super::durable_content::retained_results();
    let mut second_run = other.model.simulation.retained.runs[0].clone();
    second_run.id = 2;
    base.model.simulation.retained.runs.push(second_run);
    base.model.simulation.retained.next_run_id = 2;
    base.model
        .simulation
        .retained
        .executed_decks
        .retain(deck("original deck"));
    let edits: [fn(&mut SimulationState); 13] = [
        |state| state.retained.next_run_id = 7,
        |state| state.retained.retained_dataset_limit = Some(3),
        |state| state.retained.disk_per_run_bytes = Some(3 << 20),
        |state| state.place_shown_run(Some(1)),
        |state| state.view.active_analysis_idx = Some(1),
        |state| {
            state
                .view
                .overlay_dataset_ids
                .push(state.retained.runs[1].dataset_id)
        },
        |state| {
            let run = &state.retained.runs[1];
            let analysis = rspice_results::result_presentation::AnalysisPresentationKey::new(
                run.dataset_id,
                &run.analyses[0],
            );
            let signal = rspice_results::result_presentation::SourceWaveformPresentationKey::new(
                analysis, "V(out)",
            );
            state.plot_signal_of_another_run(&signal, true);
        },
        |state| {
            state.retained.runs[0].analyses[0]
                .label
                .push_str(" changed")
        },
        |state| state.retained.runs[0].analyses[0].waveforms[0].y.make_mut()[1] = 9.0,
        |state| state.retained.executed_decks.retain(deck("changed deck")),
        |state| state.retained.executed_decks.retain_runs(|_| false),
        |state| {
            state.retained.executed_decks =
                ExecutedDeckArchive::restore(vec![deck("restored deck")]).unwrap()
        },
        |state| {
            state.retained.runs = super::durable_content::retained_results()
                .0
                .model
                .simulation
                .retained
                .runs
        },
    ];
    for (index, edit) in edits.into_iter().enumerate() {
        let mut state = base.clone();
        let before = state
            .platform
            .project_lifecycle
            .result_cache
            .capture(&state.model.simulation);
        let frozen = serde_json::to_vec(&before).unwrap();
        edit(&mut state.model.simulation);
        let cached = state
            .platform
            .project_lifecycle
            .result_cache
            .capture(&state.model.simulation);
        let fresh = rspice_app_services::io::capture_simulation_results(&state.model.simulation);
        assert!(
            !cached.shares_content_with(&before),
            "edit {index} reused an old snapshot"
        );
        assert_eq!(
            serde_json::to_vec(&cached).unwrap(),
            serde_json::to_vec(&fresh).unwrap(),
            "edit {index}"
        );
        cached.validate().unwrap();
        assert_eq!(
            serde_json::to_vec(&before).unwrap(),
            frozen,
            "edit {index} changed a retained snapshot"
        );
        assert!(
            cached.shares_content_with(
                &state
                    .platform
                    .project_lifecycle
                    .result_cache
                    .capture(&state.model.simulation)
            )
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn runtime_changes_and_clones_reuse_results_but_invalid_edits_do_not() {
    let (mut state, _) = super::durable_content::retained_results();
    let baseline = snapshot(&state).unwrap();
    let retained = baseline.file.simulation_results.clone();
    state
        .platform
        .project_lifecycle
        .accept_project(baseline, None);
    assert!(!has_unsaved_changes(&state));
    state.model.simulation.execution.progress = 0.75;
    state.model.simulation.execution.status = "runtime status".to_owned();
    state.model.simulation.view.data_version += 1;
    state
        .model
        .simulation
        .source
        .netlist_content
        .set("runtime preview".to_owned());
    assert!(
        snapshot(&state)
            .unwrap()
            .file
            .simulation_results
            .shares_content_with(&retained)
    );
    let fork = state.clone();
    assert!(
        snapshot(&fork)
            .unwrap()
            .file
            .simulation_results
            .shares_content_with(&retained)
    );

    let elapsed = state.model.simulation.retained.runs[0].elapsed_time;
    state.model.simulation.retained.runs[0].elapsed_time = -1.0;
    assert!(snapshot(&state).is_err());
    assert!(results_unsaved(&state));
    assert!(!has_unsaved_changes(&state), "a run is no unsaved work");
    retained.validate().unwrap();
    assert!(!results_unsaved(&fork));
    state.model.simulation.retained.runs[0].elapsed_time = elapsed;
    assert!(
        !results_unsaved(&state),
        "returning to accepted content reads as written"
    );

    // A save checks every signal it writes, whatever the dirty check read.
    state.model.simulation.retained.runs[0].analyses[0].waveforms[0]
        .x
        .make_mut()[1] = f64::NAN;
    assert!(snapshot(&state).is_err());
}

/// A finished run of many signals with one sample each, as a run's results
/// are retained.
fn wide_run(sequence: u64, signals: usize) -> rspice_app_state::state::SimulationRun {
    let mut run = rspice_app_state::state::SimulationRun::new(sequence);
    run.add_analysis(
        rspice_app_state::state::AnalysisResult::new(
            1,
            rspice_app_state::state::AnalysisType::Transient,
            "Tran",
        )
        .with_waveforms(
            (0..signals)
                .map(|signal| {
                    rspice_app_state::state::RetainedTrace::new(
                        format!("V(n{signal})"),
                        vec![0.0, 1.0],
                        vec![1.0, 2.0],
                        "",
                    )
                })
                .collect(),
        ),
    );
    run.restore_provenance(rspice_app_state::state::SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.mark_running().unwrap();
    run.finish_lifecycle(rspice_app_state::state::SimulationRunLifecycle::Completed)
        .unwrap();
    run
}

/// A run that ends is told apart by its identity: its results wait for their
/// own write at once, never as unsaved work, and the check neither copies,
/// validates nor digests one signal of it. Pinning it, noting it or letting
/// it go reads as the change it is; going back reads as written.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_that_ends_waits_for_its_write_without_copying_its_signals() {
    let (mut state, _) = super::durable_content::retained_results();
    let baseline = snapshot(&state).unwrap();
    state
        .platform
        .project_lifecycle
        .accept_project(baseline, None);
    assert!(!results_unsaved(&state));
    let captures = || rspice_app_services::io::WHOLE_RESULT_CAPTURES.with(std::cell::Cell::get);
    let validations =
        || rspice_formats::project_results::RESULT_VALIDATIONS.with(std::cell::Cell::get);
    let (captured, validated) = (captures(), validations());
    let work = WorkCounts::reset();

    state
        .model
        .simulation
        .retained
        .runs
        .insert(0, wide_run(2, 20_000));
    state.model.simulation.retained.next_run_id = 2;
    assert!(results_unsaved(&state));
    assert!(!has_unsaved_changes(&state), "a run is no unsaved work");
    assert!(dirty_documents(&state).is_empty());
    let run_id = state.model.simulation.retained.runs[0].run_id;
    assert!(state.model.simulation.set_run_retention(
        run_id,
        rspice_app_state::state::RunRetention::GoldenBaseline,
    ));
    assert!(results_unsaved(&state));
    state.model.simulation.retained.runs[0].note = "the wide one".to_owned();
    assert!(results_unsaved(&state));

    assert_eq!(
        captures(),
        captured,
        "the dirty check copied the runs whole"
    );
    assert_eq!(validations(), validated, "the dirty check validated a run");
    assert_eq!(work.since().get(DatasetWalk::DatasetDigest), 0);

    state.model.simulation.retained.runs.remove(0);
    state.model.simulation.retained.next_run_id = 1;
    assert!(
        !results_unsaved(&state),
        "the history as it was saved reads as written"
    );
}

/// The record of a run's headers and the record a save writes are the same
/// run to the dirty check, for every input a save keeps.
#[test]
fn a_run_by_its_headers_compares_as_the_run_a_save_writes() {
    let (mut state, _) = super::durable_content::retained_results();
    state
        .model
        .simulation
        .retained
        .runs
        .insert(0, wide_run(2, 3));
    state.model.simulation.retained.next_run_id = 2;
    state.model.simulation.retained.runs[0].note = "noted".to_owned();
    state
        .model
        .simulation
        .retained
        .executed_decks
        .retain(deck("a deck"));
    let identity = |results: &rspice_app_services::io::ProjectSimulationResults| {
        serde_json::to_string(&results.identity()).unwrap()
    };
    let whole = rspice_app_services::io::capture_simulation_results(&state.model.simulation);
    let headers =
        rspice_app_services::io::capture_simulation_result_headers(&state.model.simulation);
    assert_eq!(identity(&headers), identity(&whole));
    assert!(headers.runs.iter().all(|run| {
        run.analyses
            .iter()
            .all(|analysis| analysis.waveforms.is_empty())
    }));
    let restored = rspice_app_services::io::simulation_state_from_results(whole.clone()).unwrap();
    assert_eq!(
        identity(&rspice_app_services::io::capture_simulation_result_headers(
            &restored
        )),
        identity(&whole),
        "a reopened run is the run that was saved"
    );
}
