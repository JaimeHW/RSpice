//! Restored history and nested source edits cannot reuse older plot evidence.

use super::*;

use crate::workbench::documents::result_document::frame_work::WorkCounts;

fn restored_spectrum(value: f64, samples: usize) -> SimulationState {
    let mut simulation = SimulationState::default();
    let run = simulation.start_run();
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![RetainedTrace::new(
            "|V(out)|",
            (1..=samples)
                .map(|sample| sample as f64)
                .collect::<Vec<_>>(),
            vec![value; samples],
            "#fff",
        )]),
    );
    run.restore_provenance(crate::state::SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.mark_running().unwrap();
    run.finish_lifecycle(crate::state::SimulationRunLifecycle::Completed)
        .unwrap();
    simulation.complete_run();
    crate::io::simulation_state_from_results(crate::io::capture_simulation_results(&simulation))
        .unwrap()
}

fn spectrum_models(
    simulation: &SimulationState,
    results: &mut ResultsState,
) -> Arc<Vec<StripModel>> {
    results.session.viewer = super::super::super::ResultViewer::Bode;
    cached_models(
        simulation,
        results,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        &Tokens::default(),
    )
}

fn stats(results: &mut ResultsState, model: &StripModel) -> Option<(f64, f64, f64)> {
    let trace = &model.traces[0];
    trace_interval_statistics(&mut results.session.derived, model, trace, None, None)
        .ok()
        .map(|stats| (stats.min, stats.max, stats.rms))
}

#[test]
fn wave_cache_restored_history_replaces_same_version_and_display_sequence() {
    let mut results = ResultsState::default();
    let old = restored_spectrum(1.0, 3);
    let before = spectrum_models(&old, &mut results);
    let generation = results.models.generation();
    let restored = restored_spectrum(10.0, 3);
    assert_eq!(old.view.data_version, restored.view.data_version);
    assert_eq!(old.retained.runs[0].id, restored.retained.runs[0].id);
    assert_ne!(
        old.retained.runs[0].dataset_id,
        restored.retained.runs[0].dataset_id
    );

    let after = spectrum_models(&restored, &mut results);
    assert_eq!(
        after[0].analysis_key.dataset_id(),
        restored.retained.runs[0].dataset_id
    );
    assert_eq!(
        after[0].traces[0].y.read_whole().unwrap().as_ref(),
        [20.0; 3]
    );
    assert_ne!(results.models.generation(), generation);
    assert_eq!(
        before[0].traces[0].y.read_whole().unwrap().as_ref(),
        [0.0; 3]
    );
}

#[test]
fn wave_cache_source_edits_refresh_conversions_ranges_stats_and_grid_shape() {
    let mut simulation = restored_spectrum(1.0, 3);
    let mut results = ResultsState::default();
    let before = spectrum_models(&simulation, &mut results);
    assert_eq!(
        pane_y_range(&mut results.session.derived, &before[0], &[0]),
        Some((-1.0, 1.0))
    );
    assert_eq!(stats(&mut results, &before[0]), Some((0.0, 0.0, 0.0)));
    let version = simulation.view.data_version;
    simulation.retained.runs[0].analyses[0].waveforms[0]
        .y
        .make_mut()
        .copy_from_slice(&[1.0, 10.0, 100.0]);

    let after = spectrum_models(&simulation, &mut results);
    assert_eq!(simulation.view.data_version, version);
    assert_eq!(
        after[0].traces[0].y.read_whole().unwrap().as_ref(),
        [0.0, 20.0, 40.0]
    );
    assert_eq!(
        pane_y_range(&mut results.session.derived, &after[0], &[0]),
        Some((0.0, 41.6))
    );
    let actual_stats = stats(&mut results, &after[0]).unwrap();
    assert_eq!((actual_stats.0, actual_stats.1), (0.0, 40.0));

    simulation.retained.runs[0].analyses[0].waveforms[0]
        .x
        .make_mut()
        .copy_from_slice(&[3.0, 2.0, 1.0]);
    let reversed = spectrum_models(&simulation, &mut results);
    assert!(!reversed[0].traces[0].shape.is_single_ascending());
    assert_eq!(
        reversed[0].traces[0].x.read_whole().unwrap().as_ref(),
        [3.0, 2.0, 1.0]
    );
    assert_eq!(
        before[0].traces[0].x.read_whole().unwrap().as_ref(),
        [1.0, 2.0, 3.0]
    );
}

#[test]
fn wave_cache_unchanged_reads_and_clones_reuse_complete_models() {
    for samples in [3, 100_000] {
        let simulation = restored_spectrum(1.0, samples);
        let mut results = ResultsState::default();
        let first = spectrum_models(&simulation, &mut results);
        let generation = results.models.generation();
        let clone = simulation.clone();
        let mut cloned_results = results.clone();
        let work = WorkCounts::reset();
        for _ in 0..12 {
            assert!(Arc::ptr_eq(
                &first,
                &spectrum_models(&simulation, &mut results)
            ));
            assert!(Arc::ptr_eq(
                &first,
                &spectrum_models(&clone, &mut cloned_results)
            ));
        }
        assert_eq!(work.since().total(), 0);
        assert_eq!(results.models.generation(), generation);
        assert_eq!(cloned_results.models.generation(), generation);
    }
}

#[test]
fn wave_cache_cursor_copy_refreshes_values_without_frame_preparation() {
    let mut state = ResultsTestHost::default();
    state.model.simulation = restored_spectrum(1.0, 3);
    let models = spectrum_models(&state.model.simulation, &mut state.results.results);
    assert_eq!(
        models[0].traces[0].y.read_whole().unwrap().as_ref(),
        [0.0; 3]
    );
    state.results.results.session.cursor_strip = Some(0);
    state.results.results.session.cursors.a = Some(1.0);
    state.model.simulation.retained.runs[0].analyses[0].waveforms[0]
        .y
        .make_mut()
        .fill(10.0);

    let copied =
        copy_cursor_text(&mut state.results_parts()).expect("the cursor has a retained readout");
    let magnitude = copied
        .lines()
        .find(|line| line.ends_with(" dB"))
        .expect("the AC readout carries decibels");
    let (_, value) = magnitude.split_once(" = ").unwrap();
    let value = value
        .strip_suffix(" dB")
        .unwrap()
        .trim()
        .parse::<f64>()
        .unwrap();
    assert_eq!(value, 20.0, "the clipboard reused old data: {copied}");
}

#[test]
fn wave_cache_family_envelopes_follow_rebuilt_model_generations() {
    let mut simulation = SimulationState::default();
    simulation
        .start_run()
        .add_analysis(family_analysis(vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0]));
    let Some(AnalysisResultFamilyMetadata::Corner { x_values, .. }) = simulation.retained.runs[0]
        .analyses[0]
        .family_metadata
        .as_mut()
    else {
        panic!("corner family fixture");
    };
    *x_values = vec![1.0, 2.0, 1.0, 2.0, 1.0, 2.0];
    let run = &simulation.retained.runs[0];
    let manifest = FamilyManifest::from_metadata(
        run.analyses[0].analysis_type,
        run.analyses[0].family_metadata.as_ref(),
    )
    .unwrap()
    .unwrap();
    let selection = SourceSampleSelection::new(run.dataset_id, 41, vec![0, 1, 2, 3, 4, 5])
        .unwrap()
        .with_family_presentation(&manifest, &family_policy())
        .unwrap();
    let mut results = ResultsState::default();
    results.set_sample_selection(Some(selection));
    results.session.viewer = super::super::super::ResultViewer::Table;
    let models = cached_models(
        &simulation,
        &mut results,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        &Tokens::default(),
    );
    let generation = results.models.generation();
    let pane = models[0].unit_panes().remove(0);
    let old = super::super::extent::family_envelopes(
        &mut results.plans.envelopes,
        generation,
        &models[0],
        &pane,
    );
    assert!(!old.series().is_empty());
    for sample in simulation.retained.runs[0].analyses[0].waveforms[0]
        .y
        .make_mut()
    {
        *sample += 100.0;
    }
    let updated = cached_models(
        &simulation,
        &mut results,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        &Tokens::default(),
    );
    let next = results.models.generation();
    assert_ne!(generation, next);
    let pane = updated[0].unit_panes().remove(0);
    let new = super::super::extent::family_envelopes(
        &mut results.plans.envelopes,
        next,
        &updated[0],
        &pane,
    );
    let view = rspice_ui_kit::plot::TraceView {
        x0: 1.0,
        x1: 2.0,
        y0: 0.0,
        y1: 1.0,
        x_scale: rspice_ui_kit::plot::XScale::Linear,
        y_scale: rspice_ui_kit::plot::XScale::Linear,
        columns: 64,
        rows: 0,
    };
    // The envelope is the family's band, folded from the members the plan
    // names in the models it was built from.
    let columns = |model: &StripModel, members: &[usize]| {
        let members: Vec<rspice_ui_kit::plot::BandMember<'_>> = members
            .iter()
            .map(|index| {
                let trace = &model.traces[*index];
                let memory = trace.x.in_memory().zip(trace.y.in_memory());
                rspice_ui_kit::plot::BandMember {
                    x: memory.map_or(&[], |(x, _)| x),
                    y: memory.map_or(&[], |(_, y)| y),
                    parametric: false,
                    shape: Some(trace.shape.as_ref()),
                    stored: memory
                        .is_none()
                        .then_some(rspice_ui_kit::plot::StoredSamples {
                            x: &trace.x,
                            y: &trace.y,
                        }),
                }
            })
            .collect();
        rspice_ui_kit::plot::DecimationCache::default().band(0, &members, view)
    };
    let old_columns = columns(&models[0], &old.series()[0].members);
    let new_columns = columns(&updated[0], &new.series()[0].members);
    assert!(
        old_columns
            .iter()
            .all(|[low, high]| low.is_finite() && high.is_finite())
    );
    for (old_column, new_column) in old_columns.iter().zip(new_columns.iter()) {
        for (old_value, new_value) in old_column.iter().zip(new_column) {
            assert!(
                (new_value - (old_value + 100.0)).abs() < 1e-9,
                "the envelope reads the rebuilt samples: {old_value} then {new_value}"
            );
        }
    }

    // Legend actions explicitly invalidate the model slot. Each rebuilt
    // projection must still advance past the envelope it replaces.
    let keys: Vec<_> = updated[0]
        .traces
        .iter()
        .filter_map(|trace| trace.family_visibility_key)
        .collect();
    assert_eq!(keys.len(), 3);
    let mut previous_generation = next;
    for key in keys {
        results.toggle_family_trace_visibility(key);
        let hidden = cached_models(
            &simulation,
            &mut results,
            ComplexNumberDisplay::MagnitudePhaseDegrees,
            &Tokens::default(),
        );
        let generation = results.models.generation();
        assert_ne!(generation, previous_generation);
        previous_generation = generation;
        // With every member hidden the pane takes no row and asks for no
        // envelope.
        let Some(pane) = hidden[0].unit_panes().into_iter().next() else {
            assert!(hidden[0].traces.iter().all(|trace| !trace.visible));
            continue;
        };
        super::super::extent::family_envelopes(
            &mut results.plans.envelopes,
            generation,
            &hidden[0],
            &pane,
        );
    }
}

#[test]
fn measurement_cache_keeps_only_the_latest_window_per_trace_branch() {
    let mut state = branches::hysteresis_run();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        &Tokens::default(),
    );
    let model = &models[0];
    for step in 1..=1000 {
        let upper = step as f64 / 1000.0;
        for branch in 0..2 {
            let stats = trace_interval_statistics(
                &mut state.results.results.session.derived,
                model,
                &model.traces[0],
                Some((0.0, upper)),
                Some(branch),
            )
            .unwrap();
            let expected = if branch == 0 { upper } else { 4.0 - upper };
            assert!((stats.mean - expected).abs() < 1e-14);
        }
    }
    assert_eq!(
        state.results.results.session.derived.window_stats_count(),
        2
    );
    let last = state
        .results
        .results
        .session
        .derived
        .stats_or(
            (
                trace_key(model, &model.traces[0]).value(),
                0.0_f64.to_bits(),
                1.0_f64.to_bits(),
                0,
            ),
            || panic!("an unchanged interval must reuse its cached measurement"),
        )
        .unwrap();
    assert_eq!(last.mean, 1.0);
}
