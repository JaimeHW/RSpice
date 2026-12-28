//! What a quick-view hardcopy derives, for the panes that derive rather than plot.
//!
//! A noise density, an FFT, an eye, a histogram: none of these are the
//! retained trace. Each is computed from it, so each can be computed from the
//! wrong evidence — a stale cache, a summary that was never produced, a
//! contributor list standing in for a spectrum — and still render something
//! plausible. These pin the derivation to the exact retained analysis it is
//! entitled to read.

use super::*;
use rspice_hardcopy::sources::{SemanticCaptionAnchor, SemanticPlot};
use rspice_results::eye_fold::EyeTimebase;

/// Whether the ordinate states `unit`: on its top value, or alone above it.
fn ordinate_reads_in(plot: &SemanticPlot, unit: &str) -> bool {
    plot.axis_ticks
        .iter()
        .any(|tick| tick.axis == SemanticAxisKind::Vertical && tick.label.ends_with(unit))
        || plot.captions.iter().any(|caption| {
            caption.anchor == SemanticCaptionAnchor::Ordinate && caption.text.starts_with(unit)
        })
}

#[test]
fn noise_quick_view_exports_retained_psd_as_amplitude_density_without_summary() {
    let analysis = AnalysisResult::new(9, AnalysisType::Noise, "Noise").with_waveforms(vec![
        RetainedTrace::new(
            "onoise",
            vec![1.0, 10.0, 100.0],
            vec![1.0e-18, 4.0e-18, 9.0e-18],
            "#00ffff",
        ),
        RetainedTrace::new(
            "noise(R1)",
            vec![1.0, 10.0, 100.0],
            vec![0.25e-18, 1.0e-18, 2.25e-18],
            "#ff00ff",
        ),
    ]);
    let state = quick_view_state(analysis, ResultViewer::NoiseContrib);
    let run = state.model.simulation.active_run().unwrap();

    assert_eq!(
        quick_result_availability(&state.model, &*state.results, run),
        RetainedHardcopySourceAvailability::Available
    );
    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic noise plot")
    };
    assert_eq!(plot.viewer, ResultViewer::NoiseContrib);
    assert_eq!(plot.traces.len(), 2);
    let samples = plot.traces[0]
        .source_samples
        .iter()
        .map(|(x, y)| (f64::from_bits(*x), f64::from_bits(*y)))
        .collect::<Vec<_>>();
    assert_eq!(
        samples.iter().map(|sample| sample.0).collect::<Vec<_>>(),
        [1.0, 10.0, 100.0]
    );
    for (actual, expected) in samples.iter().map(|sample| sample.1).zip([1.0, 2.0, 3.0]) {
        assert!((actual - expected).abs() < 1.0e-12);
    }
}

#[test]
fn zero_noise_density_remains_available_in_results_and_hardcopy() {
    for (unit, amplitude_unit) in [
        ("V²/Hz", "nV/√Hz"),
        ("A²/Hz", "nA/√Hz"),
        ("s²/Hz", "ns/√Hz"),
    ] {
        for density in [vec![0.0, 0.0, 0.0], vec![1e-18, 0.0, 4e-18]] {
            let analysis =
                AnalysisResult::new(9, AnalysisType::Noise, "Noise").with_waveforms(vec![
                    RetainedTrace::new("onoise", vec![1.0, 10.0, 100.0], density.clone(), "#fff")
                        .with_unit(unit),
                ]);
            // The screen's offering gate is also the hardcopy's offering gate.
            assert!(ordinary_noise_spectrum_is_renderable(&analysis, |_| {}));
            let state = quick_view_state(analysis, ResultViewer::NoiseContrib);
            let resolved = resolve_quick_view(&state).unwrap();
            let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
                panic!("expected noise amplitude-density plot");
            };
            assert_eq!(plot.traces.len(), 1);
            // The trace is named as the sheet names it; its unit stands at
            // the head of the ordinate.
            assert_eq!(plot.traces[0].label, "onoise density");
            assert!(
                ordinate_reads_in(plot, amplitude_unit),
                "the ordinate reads in {amplitude_unit}"
            );
            // Beside a value that has one, a zero has no place on the logarithmic ordinate.
            let logarithmic = density.iter().any(|power| *power > 0.0);
            let expected = [1.0_f64, 10.0, 100.0]
                .into_iter()
                .zip(density)
                .filter(|(_, power)| *power > 0.0 || !logarithmic)
                .map(|(frequency, power)| (frequency.to_bits(), (power.sqrt() * 1e9).to_bits()))
                .collect::<Vec<_>>();
            assert_eq!(plot.traces[0].source_samples, expected);
        }
    }
}

#[test]
fn hbnoise_quick_view_exports_retained_psd_as_amplitude_density() {
    let analysis = AnalysisResult::new(9, AnalysisType::Hbnoise, "HBNOISE").with_waveforms(vec![
        RetainedTrace::new(
            "onoise",
            vec![1.0e3, 1.0e4, 1.0e5],
            vec![1.0e-18, 4.0e-18, 9.0e-18],
            "#00ffff",
        ),
    ]);
    let state = quick_view_state(analysis, ResultViewer::NoiseContrib);
    let resolved =
        resolve_quick_view(&state).expect("HBNOISE density exports through the noise instrument");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic HBNOISE plot");
    };
    assert_eq!(plot.viewer, ResultViewer::NoiseContrib);
    assert_eq!(plot.traces.len(), 1);
    let samples = plot.traces[0]
        .source_samples
        .iter()
        .map(|(x, y)| (f64::from_bits(*x), f64::from_bits(*y)))
        .collect::<Vec<_>>();
    for (actual, expected) in samples.iter().map(|sample| sample.1).zip([1.0, 2.0, 3.0]) {
        assert!((actual - expected).abs() < 1.0e-15);
    }
}

#[test]
fn hbnoise_spot_spectrum_exports_the_exact_single_sample() {
    let analysis =
        AnalysisResult::new(9, AnalysisType::Hbnoise, "spot HBNOISE").with_waveforms(vec![
            RetainedTrace::new("onoise", vec![1e3], vec![4e-18], "#fff"),
        ]);
    let state = quick_view_state(analysis, ResultViewer::NoiseContrib);
    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected spectrum")
    };
    assert_eq!(plot.traces.len(), 1);
    assert_eq!(
        plot.traces[0].source_samples,
        vec![(1e3_f64.to_bits(), 2.0_f64.to_bits())]
    );
}

#[test]
fn noise_quick_view_rejects_contributor_only_evidence() {
    let analysis = AnalysisResult::new(10, AnalysisType::Noise, "Noise").with_waveforms(vec![
        RetainedTrace::new(
            "noise(R1)",
            vec![1.0, 10.0],
            vec![1.0e-18, 4.0e-18],
            "#ff00ff",
        ),
    ]);
    let state = quick_view_state(analysis, ResultViewer::NoiseContrib);
    let run = state.model.simulation.active_run().unwrap();

    assert!(!quick_result_availability(&state.model, &*state.results, run).is_available());
    assert!(matches!(
        resolve_quick_view(&state),
        Err(HardcopySourceError::UnavailableRetainedSource { reason, .. })
            if reason.contains("no saved analysis has results")
    ));
}

#[test]
fn a_noise_page_holds_both_references_on_axes_of_their_own() {
    let analysis = AnalysisResult::new(11, AnalysisType::Noise, "Noise").with_waveforms(vec![
        RetainedTrace::new(
            "onoise",
            vec![1.0, 10.0],
            vec![100.0e-18, 400.0e-18],
            "#00ffff",
        ),
        RetainedTrace::new("inoise", vec![1.0, 10.0], vec![1.0e-18, 4.0e-18], "#ff00ff")
            .with_unit("A²/Hz"),
    ]);
    let state = quick_view_state(analysis, ResultViewer::NoiseContrib);

    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic noise plot")
    };
    let labels: Vec<_> = plot.traces.iter().map(|trace| &trace.label).collect();
    assert_eq!(labels, ["onoise density", "inoise density"]);
    for (trace, unit, expected) in [(0, "nV/√Hz", 20.0), (1, "nA/√Hz", 2.0)] {
        assert!(ordinate_reads_in(plot, unit), "an ordinate reads in {unit}");
        let density = f64::from_bits(plot.traces[trace].source_samples[1].1);
        assert!((density - expected).abs() < 1.0e-12, "{density} {unit}");
    }
}

#[test]
fn noise_quick_view_falls_back_to_the_first_renderable_noise_analysis() {
    let mut state = quick_view_state(
        AnalysisResult::new(12, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#00ffff"),
        ]),
        ResultViewer::NoiseContrib,
    );
    state
        .model
        .simulation
        .active_run_mut()
        .unwrap()
        .analyses
        .push(
            AnalysisResult::new(13, AnalysisType::Noise, "Noise").with_waveforms(vec![
                RetainedTrace::new("onoise", vec![1.0, 10.0], vec![1.0e-18, 4.0e-18], "#ff00ff"),
            ]),
        );
    let run = state.model.simulation.active_run().unwrap();

    assert_eq!(
        quick_result_availability(&state.model, &*state.results, run),
        RetainedHardcopySourceAvailability::Available
    );
    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic noise plot")
    };
    assert_eq!(plot.traces[0].label, "onoise density");
    assert!(
        ordinate_reads_in(plot, "nV/√Hz"),
        "the ordinate reads in nV/√Hz"
    );
}

#[test]
fn fft_quick_view_ignores_stale_cache_and_global_data_version() {
    let time = (0..64)
        .map(|index| index as f64 * 1.0e-6)
        .collect::<Vec<_>>();
    let values = (0..64)
        .map(|index| (index as f64 * std::f64::consts::TAU / 8.0).sin())
        .collect::<Vec<_>>();
    let analysis =
        AnalysisResult::new(7, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(active)", time, values, "#00ffff"),
        ]);
    let mut state = quick_view_state(analysis, ResultViewer::Fft);
    state.results.analysis.fft_state.selected_source = Some("V(active)".to_owned());
    state.results.analysis.fft_state.data = Some(rspice_results_ui::fft::spectrum_fixture(
        "stale",
        &[9_999.0, 10_000.0],
        &[8_888.0, 7_777.0],
        &[0.0, 0.0],
        20_000.0,
        rspice_results_ui::fft::data::SpectrumNormalization::Peak,
    ));
    state.model.simulation.view.data_version = 9;

    let first = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = first.semantic_document() else {
        panic!("expected FFT plot")
    };
    assert_eq!(plot.viewer, ResultViewer::Fft);
    assert!(
        plot.traces[0]
            .source_samples
            .iter()
            .all(|(x, y)| *x != 9_999.0f64.to_bits() && *y != 8_888.0f64.to_bits())
    );

    state.model.simulation.view.data_version = 10_000;
    state.results.analysis.fft_state.data = Some(rspice_results_ui::fft::spectrum_fixture(
        "different stale cache",
        &[123_456.0],
        &[654_321.0],
        &[0.0],
        1.0,
        rspice_results_ui::fft::data::SpectrumNormalization::Peak,
    ));
    let second = resolve_quick_view(&state).unwrap();
    assert_eq!(
        first.authority().document_id(),
        second.authority().document_id()
    );
    assert_eq!(first.authority().revision(), second.authority().revision());
    assert_eq!(
        first.authority().content_digest(),
        second.authority().content_digest()
    );
}

/// The page holds the bins of the spectrum its sheet draws, whatever the
/// sheet is set to.
#[test]
fn a_printed_spectrum_holds_the_bins_its_sheet_draws() {
    use rspice_results::fft::pipeline::prepare_fft_input_from_columns;
    use rspice_results::fft::settings::{
        SpectrumResampling, SpectrumSampling, SpectrumScale, SpectrumSettings, SpectrumWindow,
    };
    let time = (0..=3000)
        .map(|sample| f64::from(sample) * 1.0e-6)
        .collect::<Vec<_>>();
    let values = time
        .iter()
        .map(|t| (std::f64::consts::TAU * 12.0e3 * t).sin().powi(3))
        .collect::<Vec<_>>();
    let trace = RetainedTrace::new("V(out)", time, values, "#00ffff");
    let analysis = AnalysisResult::new(7, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![trace.clone()]);
    let mut state = quick_view_state(analysis, ResultViewer::Fft);
    let fft = &mut state.results.analysis.fft_state;
    fft.adopt_settings(&SpectrumSettings {
        window: SpectrumWindow::Blackman,
        record: Some((0.4e-3, 2.8e-3)),
        sampling: SpectrumSampling::Rate(1.6e6),
        resampling: SpectrumResampling::SampleAndHold,
        padding: 4,
        averages: 3,
        scale: SpectrumScale::Magnitude,
        log_frequency: true,
        ..SpectrumSettings::default()
    });
    let input = prepare_fft_input_from_columns(
        ("V(out)", "V"),
        &trace.x,
        &trace.y,
        fft.input_options_for_waveform(),
    )
    .unwrap();
    fft.load_prepared_input(input).unwrap();
    let bins = fft
        .data
        .as_ref()
        .unwrap()
        .points
        .iter()
        .map(|bin| (bin.frequency.to_bits(), bin.magnitude.to_bits()))
        .collect::<std::collections::HashSet<_>>();

    let page = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = page.semantic_document() else {
        panic!("expected a spectrum")
    };
    assert_eq!(plot.traces.len(), 1);
    let printed = &plot.traces[0].source_samples;
    assert!(printed.len() > 100, "{}", printed.len());
    assert!(printed.iter().all(|bin| bins.contains(bin)));
}

#[test]
fn fft_quick_view_reports_unqualified_retained_evidence_as_invalid() {
    let mut time = (0..16).map(|index| index as f64).collect::<Vec<_>>();
    time[8] = time[7];
    let analysis =
        AnalysisResult::new(7, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(unqualified)", time, vec![0.0; 16], "#00ffff"),
        ]);
    let mut state = quick_view_state(analysis, ResultViewer::Fft);
    state.results.analysis.fft_state.selected_source = Some("V(unqualified)".to_owned());

    assert!(matches!(
        resolve_quick_view(&state),
        Err(HardcopySourceError::InvalidVisualizationSource(reason))
            if reason.contains("FFT input preparation failed")
                && reason.contains("increase strictly")
    ));
}

#[test]
fn eye_quick_view_reconstructs_the_interactive_source_contract() {
    let time = (0..161)
        .map(|index| index as f64 * 0.25)
        .collect::<Vec<_>>();
    let ignored = vec![42.0; time.len()];
    let selected = time
        .iter()
        .map(|time| if (*time as i64) % 2 == 0 { -1.0 } else { 1.0 })
        .collect::<Vec<_>>();
    let analysis =
        AnalysisResult::new(8, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("A(first)", time.clone(), ignored, "#ff00ff"),
            RetainedTrace::new("V(selected)", time.clone(), selected.clone(), "#00ffff"),
        ]);
    let mut state = quick_view_state(analysis, ResultViewer::Eye);
    state.results.analysis.fft_state.selected_source = Some("|V(selected)|".to_owned());
    let mut stale_eye = rspice_results_ui::eye_diagram::EyeData::new(99.0, 7);
    stale_eye.add_trace(rspice_results_ui::eye_diagram::EyeTrace::new(
        vec![0.0, 1.0],
        vec![9_999.0, 9_999.0],
    ));
    state
        .results
        .analysis
        .eye_diagram_state
        .load_data(stale_eye);

    // The data alternates every time unit. The page holds the eye folded at
    // what the sheet folds it at: the period recovered from the data, then
    // the one the reader states.
    let owner = state
        .model
        .active_specialized_viewer_cache_provenance()
        .unwrap();
    for (timebase, period) in [
        (EyeTimebase::Auto, 1.0),
        (EyeTimebase::Explicit { unit_interval: 4.0 }, 4.0),
    ] {
        state.results.results.set_eye_timebase(owner, timebase);
        let (expected, _) =
            rspice_results::eye_fold::build_eye_from_waveform(&time, &selected, timebase);
        let expected = expected.unwrap();
        assert!((expected.bit_period - period).abs() < 1.0e-3);
        let resolved = resolve_quick_view(&state).unwrap();
        let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
            panic!("expected eye plot")
        };
        assert_eq!(plot.traces.len(), expected.traces.len());
        for (actual, expected) in plot.traces.iter().zip(expected.traces.iter()) {
            assert_eq!(
                actual.source_samples,
                expected
                    .time
                    .iter()
                    .copied()
                    .zip(expected.amplitude.iter().copied())
                    .map(|(x, y)| (x.to_bits(), y.to_bits()))
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn histogram_quick_view_derives_only_from_active_monte_carlo_metadata() {
    let samples = vec![-2.0, -1.0, 0.0, 1.0, 2.0];
    let analysis = AnalysisResult::new(9, AnalysisType::MonteCarlo, "Monte Carlo")
        .with_family_metadata(AnalysisResultFamilyMetadata::MonteCarlo {
            member_measurements: Vec::new(),
            seed: 17,
            runs_requested: samples.len(),
            runs_completed: samples.len(),
            failures: 0,
            all_converged: true,
            variables: vec![MonteCarloVariableMetadata {
                mean_confidence: None,
                name: "gain".to_owned(),
                samples: samples.clone(),
                mean: 0.0,
                std_dev: 2.5f64.sqrt(),
                min: -2.0,
                max: 2.0,
            }],
        });
    let mut state = quick_view_state(analysis, ResultViewer::Hist);
    state.results.analysis.histogram_state.bin_count = 5;
    state.results.analysis.histogram_state.selected = Some("gain".to_owned());
    let onscreen = rspice_app_results::workbench::documents::result_document::active_histogram(
        state.results_reads(),
    )
    .unwrap();

    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected histogram plot")
    };
    assert_eq!(plot.traces[0].label, "gain");
    assert_eq!(
        plot.traces[0].source_samples,
        onscreen
            .bins
            .iter()
            .map(|bin| (bin.center().to_bits(), (bin.count as f64).to_bits()))
            .collect::<Vec<_>>()
    );
    let retained_count = plot.traces[0]
        .source_samples
        .iter()
        .map(|(_, count)| f64::from_bits(*count))
        .sum::<f64>();
    assert_eq!(retained_count, samples.len() as f64);
    assert!(
        plot.traces[0]
            .source_samples
            .iter()
            .all(|(center, _)| *center != 9_999.0f64.to_bits())
    );
    // A point population keeps its exact coordinate/count and a visible bar
    // with presentation width, even though its exact bin has zero width.
    let Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. }) =
        state.model.simulation.retained.runs[0].analyses[0]
            .family_metadata
            .as_mut()
    else {
        unreachable!()
    };
    variables[0].samples.fill(1.0);
    variables[0].mean = 1.0;
    variables[0].std_dev = 0.0;
    variables[0].min = 1.0;
    variables[0].max = 1.0;
    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        unreachable!()
    };
    assert_eq!(
        plot.traces[0].source_samples,
        vec![(1.0f64.to_bits(), 5.0f64.to_bits())]
    );
    assert_eq!(plot.traces[0].paths.len(), 1);
    assert_eq!(plot.traces[0].paths[0].len(), 5);
    assert_eq!(
        plot.traces[0].paths[0].first(),
        plot.traces[0].paths[0].last()
    );

    for mode in rspice_results::histogram::HistogramDisplayMode::ALL {
        state.results.analysis.histogram_state.mode = mode;
        if mode == rspice_results::histogram::HistogramDisplayMode::Pdf {
            assert!(resolve_quick_view(&state).is_err());
            state.results.analysis.histogram_state.custom_range = true;
            state.results.analysis.histogram_state.custom_min = 0.0;
            state.results.analysis.histogram_state.custom_max = 2.0;
        }
        let onscreen = rspice_app_results::workbench::documents::result_document::active_histogram(
            state.results_reads(),
        )
        .unwrap();
        let display =
            rspice_app_results::workbench::documents::result_document::active_histogram_display(
                state.results_reads(),
            )
            .unwrap();
        let resolved = resolve_quick_view(&state).unwrap();
        let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
            unreachable!()
        };
        assert_eq!(
            plot.traces[0].source_samples,
            display
                .source_points(&onscreen)
                .iter()
                .map(|(x, y)| (x.to_bits(), y.to_bits()))
                .collect::<Vec<_>>()
        );
        assert!(
            plot.captions
                .iter()
                .any(|caption| caption.text.contains(mode.label()))
        );
        state.results.analysis.histogram_state.custom_range = false;
    }
}

/// The page carries the reading, not only the samples.
///
/// A quick marker the reader anchored, and the A/B cursors they placed, were
/// absent from every printed quick-view page: the capture froze the retained
/// samples and the viewer controls and nothing else. They are placed here
/// through the same mapping the traces go through, so a marker sits on its
/// curve on the page for the reason it sits on it on screen — and the exact
/// source coordinates travel beside the geometry.
#[test]
fn a_printed_quick_view_carries_the_markers_and_cursors_the_reader_placed() {
    use rspice_app_results::workbench::documents::result_document::{
        MarkerPlacement, place_marker, remove_marker, waves::source_waveform_anchor, working_view,
    };

    let analysis =
        AnalysisResult::new(4, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0, 2.0], vec![0.0, 4.0, 8.0], "#0af"),
        ]);
    let mut state = quick_view_state(analysis, ResultViewer::Waves);
    {
        let mut parts = state.results_parts();
        working_view::sync(&mut parts);
        working_view::capture(&mut parts);
    }
    let (analysis_key, anchor) =
        source_waveform_anchor(&mut state.results_parts(), "V(out)").expect("V(out) is drawn");
    let marker = place_marker(
        &mut state.results_parts(),
        MarkerPlacement {
            analysis: analysis_key,
            anchor,
            trace_name: "V(out)".to_owned(),
            x: 1.0,
            samples: &vec![0.0, 1.0, 2.0].into(),
        },
    )
    .expect("the working view keeps the marker");
    state.results.results.session.cursor_strip = Some(0);
    state.results.results.session.cursors.a = Some(0.0);
    state.results.results.session.cursors.b = Some(2.0);

    let resolved = resolve_quick_view(&state).expect("quick view resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected a semantic waveform plot")
    };

    // The marker rides its trace: the exact source coordinates travel, and
    // the resampled Y is the trace's own value at the anchor.
    assert_eq!(plot.markers.len(), 1, "{:?}", plot.markers);
    let marker_id = marker;
    let marker = &plot.markers[0];
    assert_eq!(marker.label, format!("M{}", marker_id.marker_id.get()));
    assert_eq!(marker.source_x_bits, Some(1.0f64.to_bits()));
    assert_eq!(marker.source_y_bits, Some(4.0f64.to_bits()));
    assert_eq!(marker.trace_id, Some(plot.traces[0].trace_id));

    // The anchor is the midpoint of a linear 0..2 sweep, so it lands on the
    // horizontal centre of the axis rectangle.
    let position = marker.position.expect("a marker carries a page position");
    assert_eq!(position.x_um, PLOT_WIDTH_UM / 2);

    // Both cursors are full-height lines at their own source X: A on the
    // left inset, B on the right.
    let cursors: Vec<&str> = plot
        .cursors
        .iter()
        .map(|cursor| cursor.label.as_str())
        .collect();
    assert_eq!(cursors, ["A", "B"]);
    let a = &plot.cursors[0];
    let b = &plot.cursors[1];
    assert_eq!(a.source_x_bits, 0.0f64.to_bits());
    assert_eq!(b.source_x_bits, 2.0f64.to_bits());
    assert_eq!(a.start.x_um, a.end.x_um);
    assert_eq!(b.start.x_um, b.end.x_um);
    assert!(a.start.x_um < b.start.x_um);
    assert_ne!(a.start.y_um, a.end.y_um);

    // A page with nothing placed on it carries neither.
    remove_marker(&mut state.results_parts(), marker_id);
    state.results.results.session.cursors.a = None;
    state.results.results.session.cursors.b = None;
    let bare = resolve_quick_view(&state).expect("quick view resolves");
    let HardcopySemanticDocument::Plot(bare) = bare.semantic_document() else {
        panic!("expected a semantic waveform plot")
    };
    assert!(bare.markers.is_empty());
    assert!(bare.cursors.is_empty());
}

/// A trace the reader hid does not print.
///
/// The capture filtered on the dataset's own `visible` flag, which a session
/// override never touches, so a trace hidden on the sheet stayed on the page.
#[test]
fn a_trace_hidden_on_the_sheet_is_not_printed() {
    let analysis =
        AnalysisResult::new(5, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#0af"),
            RetainedTrace::new("V(mid)", vec![0.0, 1.0], vec![0.0, 0.5], "#fa0"),
        ]);
    let mut state = quick_view_state(analysis, ResultViewer::Waves);

    let resolved = resolve_quick_view(&state).expect("quick view resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected a semantic waveform plot")
    };
    assert_eq!(plot.traces.len(), 2);

    rspice_app_results::workbench::documents::result_document::toggle_visibility(
        &mut state.results_parts(),
        0,
        1,
    );
    let resolved = resolve_quick_view(&state).expect("quick view resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected a semantic waveform plot")
    };
    assert_eq!(
        plot.traces
            .iter()
            .map(|trace| trace.label.as_str())
            .collect::<Vec<_>>(),
        ["V(out)"]
    );
}

/// A frequency response prints on the axis it is read on.
///
/// The page mapped every sheet the same way — value minus minimum, over the
/// span, across the frame — so a 1 Hz to 1 MHz sweep printed with five of its
/// six decades squeezed into the leftmost tenth of the frame, under nine
/// evenly spaced division lines ruled across a span that has no even
/// divisions. The decade positions below are the analytic oracle: on a log
/// axis each decade occupies an equal share of the frame, so the midpoint of
/// a six-decade sweep is the middle of the plot and 10 Hz sits one fifth in.
#[test]
fn a_frequency_sweep_is_printed_in_decades_and_ruled_at_them() {
    let frequency = (0..=6)
        .map(|decade| 10.0f64.powi(decade))
        .collect::<Vec<_>>();
    let gain = frequency.iter().map(|_| 1.0).collect::<Vec<_>>();
    let analysis = AnalysisResult::new(6, AnalysisType::Disto, "DISTO")
        .with_waveforms(vec![RetainedTrace::new("V(out)", frequency, gain, "#0af")]);
    let state = quick_view_state(analysis, ResultViewer::Bode);

    let resolved = resolve_quick_view(&state).expect("the sweep resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected a semantic frequency plot")
    };

    assert_eq!(plot.x_scale, AxisScale::Logarithmic);

    // Seven decade lines, each captioned with the frequency it stands for.
    let major = plot
        .axis_ticks
        .iter()
        .filter(|tick| tick.major && tick.axis == SemanticAxisKind::Horizontal)
        .collect::<Vec<_>>();
    assert_eq!(major.len(), 7, "{:?}", plot.axis_ticks);
    assert_eq!(
        major
            .iter()
            .map(|tick| tick.label.as_str())
            .collect::<Vec<_>>(),
        ["1", "10", "100", "1k", "10k", "100k", "1M"]
    );
    // A span of exactly six decades still rules its mantissas, because that
    // is what the sheet rules: `ui::plot::scale::minor_grid_values` stands
    // them down past six decades of *span*, and the page follows the sheet.
    // Eight above each of the first six decades; the seventh is the window's
    // own right edge and has nothing above it.
    assert_eq!(
        plot.axis_ticks.iter().filter(|tick| !tick.major).count(),
        48,
        "{:?}",
        plot.axis_ticks
    );

    // Equal decades: 1 Hz on the left inset, 1 kHz in the middle, 1 MHz on
    // the right edge. Under the old linear mapping 1 kHz sat a thousandth of
    // the way across.
    let position = |index: usize| major[index].start.x_um;
    assert_eq!(position(0), PLOT_INSET_UM);
    assert_eq!(position(3), PLOT_WIDTH_UM / 2);
    assert_eq!(position(6), PLOT_WIDTH_UM - PLOT_INSET_UM);
    assert_eq!(
        position(1) - position(0),
        position(6) - position(5),
        "every decade occupies the same width"
    );

    // A sweep of two decades rules its minor lines as well, eight to a decade.
    let frequency = [1.0, 10.0, 100.0];
    let analysis = AnalysisResult::new(7, AnalysisType::Disto, "DISTO").with_waveforms(vec![
        RetainedTrace::new("V(out)", frequency.to_vec(), vec![1.0, 1.0, 1.0], "#0af"),
    ]);
    let state = quick_view_state(analysis, ResultViewer::Bode);
    let resolved = resolve_quick_view(&state).expect("the sweep resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected a semantic frequency plot")
    };
    assert_eq!(
        plot.axis_ticks
            .iter()
            .filter(|tick| tick.major && tick.axis == SemanticAxisKind::Horizontal)
            .count(),
        3
    );
    assert_eq!(
        plot.axis_ticks.iter().filter(|tick| !tick.major).count(),
        16,
        "eight minor lines above each of the first two decades, none above the last"
    );
    assert!(
        plot.axis_ticks
            .iter()
            .all(|tick| tick.major != tick.label.is_empty()),
        "a minor line carries no caption, and a decade always does"
    );
}

/// The spectrum prints in the unit its sheet reads.
///
/// The FFT sheet is a decibel instrument — it plots `magnitude_db` against a
/// reference-aware level unit — and the page took the linear magnitude, so a
/// printed spectrum showed one peak on a flat floor where the sheet showed
/// every harmonic above a noise floor sixty decibels down.
#[test]
fn the_printed_spectrum_is_in_decibels() {
    let time = (0..64)
        .map(|index| index as f64 * 1.0e-6)
        .collect::<Vec<_>>();
    let values = (0..64)
        .map(|index| (index as f64 * std::f64::consts::TAU / 8.0).sin())
        .collect::<Vec<_>>();
    let analysis = AnalysisResult::new(8, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![RetainedTrace::new("V(active)", time, values, "#0af")]);
    let mut state = quick_view_state(analysis, ResultViewer::Fft);
    state.results.analysis.fft_state.selected_source = Some("V(active)".to_owned());

    let resolved = resolve_quick_view(&state).expect("the spectrum resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected a semantic spectrum plot")
    };

    assert_eq!(plot.y_scale, AxisScale::Decibels);
    // The sheet's frequency axis is linear, so the page's is too.
    assert_eq!(plot.x_scale, AxisScale::Linear);
    assert!(
        plot.axis_ticks
            .iter()
            .any(|tick| tick.axis == SemanticAxisKind::Horizontal && !tick.label.is_empty())
    );
    assert!(
        plot.axis_ticks
            .iter()
            .any(|tick| tick.axis == SemanticAxisKind::Vertical && !tick.label.is_empty())
    );

    let levels = plot.traces[0]
        .source_samples
        .iter()
        .map(|(_, y)| f64::from_bits(*y))
        .collect::<Vec<_>>();
    // Decibels: the peak is near zero and the floor is far below it. A linear
    // magnitude spectrum of the same signal is bounded by one and above zero.
    let peak = levels.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let floor = levels.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(peak <= 0.5, "peak level {peak} is not a decibel level");
    assert!(
        floor < -20.0,
        "floor level {floor} did not come from a decibel projection"
    );
}

/// A failed noise solve is not printable evidence.
///
/// The hardcopy resolver carried its own copy of the sheet's renderability
/// predicate, and that copy had no success gate. A noise run that did not
/// converge retains whatever vectors the engine emitted before it gave up;
/// the sheet refuses to draw them and the page must refuse to print them.
#[test]
fn a_failed_noise_solve_is_neither_offered_nor_printed() {
    let mut analysis = AnalysisResult::new(9, AnalysisType::Noise, "Noise").with_waveforms(vec![
        RetainedTrace::new(
            "onoise",
            vec![1.0, 10.0, 100.0],
            vec![1.0e-18, 4.0e-18, 9.0e-18],
            "#00ffff",
        ),
    ]);
    analysis.success = false;
    analysis.error_message = Some("noise analysis did not converge".to_owned());

    let mut state = quick_view_state(analysis, ResultViewer::NoiseContrib);
    let run = state.model.simulation.active_run().unwrap();

    assert!(!quick_result_availability(&state.model, &*state.results, run).is_available());
    assert!(resolve_quick_view(&state).is_err());

    // And it does not shadow one that did converge. The run-wide fallback
    // scanned for the first analysis the ungated predicate accepted, so a run
    // that solved noise twice — once badly, once well — bound the page to the
    // failed attempt and then refused the whole page for being unsuccessful.
    state.model.simulation.retained.runs[0].analyses.push(
        AnalysisResult::new(10, AnalysisType::Noise, "Noise").with_waveforms(vec![
            RetainedTrace::new("onoise", vec![1.0, 10.0], vec![1.0e-18, 4.0e-18], "#0ff"),
        ]),
    );
    state.model.simulation.retained.runs[0]
        .analyses
        .push(AnalysisResult::new(11, AnalysisType::Transient, "TRAN"));
    state.model.simulation.view.active_analysis_idx = Some(2);
    let run = state.model.simulation.active_run().unwrap();
    assert_eq!(
        quick_result_availability(&state.model, &*state.results, run),
        RetainedHardcopySourceAvailability::Available
    );
    let page = resolve_quick_view(&state).expect("the spectrum that converged prints");
    let HardcopySemanticDocument::Plot(plot) = page.semantic_document() else {
        panic!("one strip is one page")
    };
    assert_eq!(plot.traces[0].source_samples.len(), 2);
}

/// A page of the noise sheet is a strip of it, under the name of the analysis the strip is of.
///
/// The phase noise of the run stands on a sheet of its own, so whichever analysis is selected the
/// noise sheet draws the one spectrum, and the page never gives it the selected one's name.
#[test]
fn a_selected_noise_analysis_is_never_substituted_on_the_printed_page() {
    let phase = AnalysisResult::new(1, AnalysisType::Pnoise, "PNOISE").with_waveforms(vec![
        RetainedTrace::new(
            "phase_noise",
            vec![1.0, 10.0],
            vec![1.0e-18, 4.0e-18],
            "#fff",
        ),
    ]);
    let ordinary = AnalysisResult::new(2, AnalysisType::Noise, "NOISE").with_waveforms(vec![
        RetainedTrace::new("onoise", vec![1.0, 10.0], vec![1.0e-18, 4.0e-18], "#fff"),
    ]);
    let transient = AnalysisResult::new(3, AnalysisType::Transient, "TRAN");

    let mut state = quick_view_state(phase, ResultViewer::NoiseContrib);
    state.model.simulation.retained.runs[0]
        .analyses
        .push(ordinary);
    state.model.simulation.retained.runs[0]
        .analyses
        .push(transient);

    for selected in 0..3 {
        state.model.simulation.view.active_analysis_idx = Some(selected);
        let page = resolve_quick_view(&state).expect("the sheet has a strip");
        let name = page.authority().display_name();
        assert!(name.ends_with(" \u{b7} NOISE"), "{name}");
    }
}

/// The page is taken from the sheet as the reader left it.
///
/// Traces they hid, cursors they placed and markers they anchored all travel
/// with the capture, because those are the reading. The window they zoomed
/// into did not: the page re-derived its own extents from every retained
/// sample, so printing a detail a reader had pinned handed back the whole
/// sweep.
#[test]
fn a_pinned_window_is_part_of_the_page_the_reader_captured() {
    let analysis = AnalysisResult::new(4, AnalysisType::Transient, "TRAN").with_waveforms(vec![
        RetainedTrace::new(
            "V(out)",
            vec![0.0, 0.25, 0.5, 0.75, 1.0],
            vec![0.0, 1.0, 0.0, -1.0, 0.0],
            "#00ffff",
        ),
    ]);
    let mut state = quick_view_state(analysis, ResultViewer::Waves);

    let point_count = |state: &AppState| {
        let resolved = resolve_quick_view(state).expect("the retained transient resolves");
        let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
            panic!("expected a semantic waveform plot")
        };
        plot.traces[0].paths.iter().map(Vec::len).sum::<usize>()
    };

    assert_eq!(point_count(&state), 5, "the whole sweep is five samples");

    // Every zoom the waveform strip records is keyed to the analysis.
    let analysis_key = {
        let run = state.model.simulation.active_run().expect("active run");
        rspice_app_results::workbench::documents::result_document::AnalysisPresentationKey::new(
            run.dataset_id,
            &run.analyses[0],
        )
    };
    state
        .results
        .results
        .session
        .analysis_plot_view_pane_mut(ResultViewer::Waves, analysis_key, 0)
        .apply(&rspice_app_workbench::ui::plot::ViewChange {
            x: Some((0.4, 0.6)),
            y: None,
            reset: false,
            x_fitted: false,
        });

    assert_eq!(
        point_count(&state),
        3,
        "the window the strip records against the analysis never reached the page"
    );
}

/// One pane's ordinate bounds that pane alone.
///
/// A waveform strip splits by unit, volts on one pane and amps on the next, and a Ctrl+wheel
/// zoom moves the ordinate of the pane under the pointer. The page keeps it there: the volt pane
/// spans the volts the reader zoomed to, and the amps are as they were.
#[test]
fn a_panes_ordinate_bounds_that_pane_on_the_page() {
    let analysis = AnalysisResult::new(6, AnalysisType::Transient, "TRAN").with_waveforms(vec![
        RetainedTrace::new(
            "V(out)",
            vec![0.0, 0.5, 1.0],
            vec![0.0, 2.5, 5.0],
            "#00ffff",
        ),
        RetainedTrace::new(
            "I(R1)",
            vec![0.0, 0.5, 1.0],
            vec![1.0e-3, 2.0e-3, 3.0e-3],
            "#ff00ff",
        ),
    ]);
    let mut state = quick_view_state(analysis, ResultViewer::Waves);
    let analysis_key = {
        let run = state.model.simulation.active_run().expect("active run");
        rspice_app_results::workbench::documents::result_document::AnalysisPresentationKey::new(
            run.dataset_id,
            &run.analyses[0],
        )
    };

    let printed = |state: &AppState, label: &str| {
        let resolved = resolve_quick_view(state).expect("the retained transient resolves");
        let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
            panic!("expected a semantic waveform plot")
        };
        let trace = plot
            .traces
            .iter()
            .find(|trace| trace.label == label)
            .unwrap_or_else(|| panic!("{label} is a visible retained waveform"));
        trace
            .paths
            .iter()
            .flatten()
            .map(|point| point.y_um)
            .collect::<Vec<_>>()
    };

    let ordinates = printed(&state, "I(R1)");
    assert!(!ordinates.is_empty(), "the amps trace is on the page");
    let unbounded_spread = {
        let mut sorted = ordinates.clone();
        sorted.sort_unstable();
        sorted[sorted.len() - 1] - sorted[0]
    };
    assert!(
        unbounded_spread > 0,
        "the amps trace is drawn with a spread of its own"
    );

    // A Ctrl+wheel zoom into the top of the volt pane. Nothing about the
    // amps pane changed.
    state
        .results
        .results
        .session
        .analysis_plot_view_pane_mut(ResultViewer::Waves, analysis_key, 0)
        .apply(&rspice_app_workbench::ui::plot::ViewChange {
            x: None,
            y: Some((4.0, 5.0)),
            reset: false,
            x_fitted: false,
        });

    let ordinates = printed(&state, "I(R1)");
    assert!(
        !ordinates.is_empty(),
        "a volt window on pane 0 clipped the amps trace off the printed page"
    );
    let mut sorted = ordinates;
    sorted.sort_unstable();
    assert_eq!(
        sorted[sorted.len() - 1] - sorted[0],
        unbounded_spread,
        "a volt window on pane 0 flattened the amps trace on the printed page"
    );
    // From 4 V to 5 V the volt trace crosses its whole pane.
    let resolved = resolve_quick_view(&state).expect("the retained transient resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected a semantic waveform plot")
    };
    let volts = printed(&state, "V(out)");
    let pane = plot.frames[0];
    assert_eq!(volts.iter().min(), Some(&pane.minimum.y_um));
    assert_eq!(volts.iter().max(), Some(&pane.maximum.y_um));
}

/// A run of a hundred Monte Carlo trials prints as its sheet draws it: one page, the trials in
/// one ink and one entry of the key.
#[test]
fn a_run_of_a_hundred_trials_is_one_page() {
    use rspice_app_state::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    use rspice_results::provenance::{AnalysisResultFamilyMember, AnalysisResultProvenance};
    let trial = |index: usize| {
        let provenance = AnalysisResultProvenance::new(
            AnalysisInstanceId::new(),
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([7; 32]),
            Vec::new(),
        )
        .unwrap()
        .with_family_member(Some(AnalysisResultFamilyMember::MonteCarloTrial { index }))
        .unwrap();
        AnalysisResult::new(
            index as u64 + 1,
            AnalysisType::Transient,
            format!("Transient \u{b7} trial {}", index + 1),
        )
        .with_waveforms(vec![RetainedTrace::new(
            "V(out)",
            vec![0.0, 1.0],
            vec![0.0, 1.0 + index as f64 / 100.0],
            "#0af",
        )])
        .with_provenance(provenance)
    };
    let mut state = quick_view_state(trial(0), ResultViewer::Waves);
    let run = state.model.simulation.active_run_mut().expect("the run");
    run.analyses.extend((1..100).map(trial));
    let resolved = resolve_quick_view(&state).expect("the family prints");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("one page for the family")
    };
    let [family] = plot.traces.as_slice() else {
        panic!("{} entries", plot.traces.len())
    };
    assert_eq!(family.key_label(), "V(out) \u{b7} 100 trials");
    assert_eq!(family.paths.len(), 100);
}

/// Every response on the Bode sheet is on its page, magnitude and phase on their own axes, and
/// over a linear frequency where the reader set one.
#[test]
fn a_printed_bode_holds_every_response_on_the_sheets_frequency_axis() {
    let frequency = vec![1.0, 10.0, 100.0];
    let response = |name: &str, gain: f64| {
        [
            RetainedTrace::new(
                format!("|{name}|"),
                frequency.clone(),
                vec![gain, gain, gain / 10.0],
                "#0af",
            ),
            RetainedTrace::new(
                format!("phase({name})"),
                frequency.clone(),
                vec![0.0, -10.0, -90.0],
                "#fa0",
            ),
        ]
    };
    let analysis = AnalysisResult::new(2, AnalysisType::Ac, "AC").with_waveforms(
        [response("V(in)", 1.0), response("V(out)", 10.0)]
            .into_iter()
            .flatten()
            .collect(),
    );
    let mut state = quick_view_state(analysis, ResultViewer::Bode);
    let page = |state: &AppState| {
        let resolved = resolve_quick_view(state).expect("the sheet prints");
        let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
            panic!("the strip prints as a plot")
        };
        plot.clone()
    };
    let decades = page(&state);
    assert_eq!(decades.traces.len(), 4);
    assert_eq!(decades.frames.len(), 2);
    assert_eq!(decades.x_scale, AxisScale::Logarithmic);
    state.results.results.session.ac_display.linear_frequency = true;
    assert_eq!(page(&state).x_scale, AxisScale::Linear);
}

/// Every signal of the run is saved unticked. The polar sheet draws the one
/// chosen on it and the phase-noise sheet every phase noise, whatever is
/// ticked; the harmonic sheet draws those ticked. Each page holds what its
/// sheet draws.
#[test]
fn a_page_of_any_sheet_holds_the_signals_the_sheet_draws() {
    let complex = |name: &str| {
        let mut signal = RetainedTrace::new(
            format!("|{name}|"),
            vec![1.0e6, 2.0e6, 3.0e6],
            vec![1.0, 0.5, 0.25],
            "#ffbd2e",
        )
        .with_complex_components(name, vec![1.0, 0.5, 0.25], vec![0.0, 0.0, 0.0]);
        signal.visible = false;
        signal
    };
    let labels = |state: &AppState| {
        let page = resolve_quick_view(state).expect("the sheet prints");
        let HardcopySemanticDocument::Plot(plot) = page.semantic_document() else {
            panic!("the sheet prints as a plot")
        };
        plot.traces
            .iter()
            .filter(|trace| !trace.companion)
            .map(|trace| trace.label.clone())
            .collect::<Vec<_>>()
    };
    let offered = |state: &AppState| {
        let run = state.model.simulation.active_run().unwrap();
        quick_result_availability(&state.model, &*state.results, run).is_available()
    };

    let mut polar = quick_view_state(
        AnalysisResult::new(1, AnalysisType::Ac, "AC")
            .with_waveforms(vec![complex("V(in)"), complex("V(out)")]),
        ResultViewer::Polar,
    );
    polar.results.results.session.polar.quantity = Some("|V(out)|".to_owned());
    assert!(offered(&polar));
    assert_eq!(labels(&polar), ["|V(out)|"]);

    let mut noise = RetainedTrace::new(
        "phase_noise",
        vec![1.0, 1.0e3, 1.0e6],
        vec![-72.0, -103.0, -132.0],
        "#ffbd2e",
    );
    noise.visible = false;
    let noise = quick_view_state(
        AnalysisResult::new(1, AnalysisType::Pnoise, "PNOISE")
            .with_waveforms(vec![noise])
            .with_family_metadata(super::phase_noise_metadata()),
        ResultViewer::PhaseNoise,
    );
    assert!(offered(&noise));
    assert_eq!(labels(&noise), ["phase_noise"]);

    let mut harmonics = quick_view_state(
        AnalysisResult::new(1, AnalysisType::HarmonicBalance, "HB")
            .with_waveforms(vec![complex("V(in)"), complex("V(out)")]),
        ResultViewer::HarmonicBalance,
    );
    assert!(!offered(&harmonics), "nothing is ticked");
    let run = harmonics.model.simulation.active_run().unwrap();
    let key = rspice_results::result_presentation::SourceWaveformPresentationKey::new(
        rspice_results::result_presentation::AnalysisPresentationKey::new(
            run.dataset_id,
            &run.analyses[0],
        ),
        "|V(out)|",
    );
    harmonics
        .results
        .results
        .session
        .waveform_visibility
        .insert(key, true);
    assert!(offered(&harmonics));
    assert_eq!(labels(&harmonics), ["V(out)"]);
}
