//! Histogram readers must use one current population for bins and statistics.

use super::super::ActiveViewer;
use super::*;
use crate::state::{AnalysisResult, AnalysisType, SimulationRunLifecycle, SimulationRunProvenance};
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use rspice_ui_kit::raster::HeadlessContext as _;

fn state_with(variable: MonteCarloVariableMetadata) -> ResultsTestHost {
    let count = variable.samples.len();
    let analysis = AnalysisResult::new(1, AnalysisType::MonteCarlo, "MC").with_family_metadata(
        AnalysisResultFamilyMetadata::MonteCarlo {
            seed: 7,
            runs_requested: count,
            runs_completed: count,
            failures: 0,
            all_converged: true,
            variables: vec![variable],
            member_measurements: Vec::new(),
        },
    );
    let mut state = ResultsTestHost::default();
    let run = state.model.simulation.start_run();
    run.add_analysis(analysis);
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.mark_running().unwrap();
    run.finish_lifecycle(SimulationRunLifecycle::Completed)
        .unwrap();
    state.model.simulation.complete_run();
    state
}

/// Whether the plan judges the distribution against the run's own yield.
fn judges_the_run_yield(plan: &HistPlan) -> bool {
    plan.limits
        .is_some_and(|limits| limits.source == LimitSource::Yield)
}

fn paint(state: &mut ResultsTestHost, panel: bool) -> String {
    fn collect(shape: &egui::Shape, text: &mut String) {
        match shape {
            egui::Shape::Text(value) => {
                text.push_str(value.galley.text());
                text.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, text)),
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 900.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if panel {
                    right_panel(ui, &mut state.results_parts());
                } else {
                    show(ui, &mut state.results_parts());
                }
            });
        },
    );
    let mut text = String::new();
    for shape in &output.shapes {
        collect(&shape.shape, &mut text);
    }
    for primitive in ctx.tessellate(output.shapes, output.pixels_per_point) {
        if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
            assert!(
                mesh.vertices
                    .iter()
                    .all(|vertex| vertex.pos.x.is_finite() && vertex.pos.y.is_finite())
            );
        }
    }
    text
}

#[test]
fn hist_source_restoration_opens_the_current_population_without_cached_bins() {
    let original = state_with(super::tests::mc_variable("gain"));
    let mut state = ResultsTestHost::default();
    state.model.simulation = crate::io::simulation_state_from_results(
        crate::io::capture_simulation_results(&original.model.simulation),
    )
    .unwrap();
    assert!(
        state
            .results_reads()
            .viewer_capability(ActiveViewer::Histogram)
            .available
    );
    assert!(paint(&mut state, false).contains("gain"));
    assert!(paint(&mut state, true).contains("Std dev"));
    let text = paint(&mut state, false);
    assert!(text.contains("gain"), "{text}");
}

#[test]
fn hist_selection_preserves_the_measurement_name_across_reordering_and_removal() {
    let mut state = state_with(super::tests::mc_variable("gain"));
    state.results.analysis.histogram_state.selected = Some("gain".to_owned());
    let Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. }) =
        state.model.simulation.retained.runs[0].analyses[0]
            .family_metadata
            .as_mut()
    else {
        unreachable!()
    };
    let mut other = variables[0].clone();
    other.name = "offset".to_owned();
    other.samples.fill(99.0);
    other.mean = 99.0;
    other.std_dev = 0.0;
    other.min = 99.0;
    other.max = 99.0;
    variables.insert(0, other);
    let histogram = active_histogram(state.results_reads()).unwrap();
    assert_eq!(histogram.name, "gain");
    assert_eq!(histogram.data_max, 3.0);
    let Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. }) =
        state.model.simulation.retained.runs[0].analyses[0]
            .family_metadata
            .as_mut()
    else {
        unreachable!()
    };
    variables.remove(1);
    assert!(active_histogram(state.results_reads()).is_none());
    assert!(paint(&mut state, false).contains("selected measurement is unavailable"));
    state.results.analysis.histogram_state.selected = Some("offset".to_owned());
    assert_eq!(
        active_histogram(state.results_reads()).unwrap().data_max,
        99.0
    );
}

#[test]
fn hist_modes_refresh_projection_and_keep_point_density_unavailable() {
    let mut state = state_with(super::tests::mc_variable("gain"));
    let count = hist_plan(state.results_reads(), "gain");
    for mode in HistogramDisplayMode::ALL {
        state.results.analysis.histogram_state.mode = mode;
        let plan = hist_plan(state.results_reads(), "gain");
        assert_eq!(plan.display.as_ref().unwrap().mode, mode);
        if mode != HistogramDisplayMode::Count {
            assert_ne!(plan.display_source, count.display_source);
        }
        let text = paint(&mut state, false);
        assert!(text.contains(mode.label()), "{text}");
    }
    let mut state = state_with(MonteCarloVariableMetadata {
        mean_confidence: None,
        name: "constant".to_owned(),
        samples: vec![1.0; 3],
        mean: 1.0,
        std_dev: 0.0,
        min: 1.0,
        max: 1.0,
    });
    state.results.analysis.histogram_state.mode = HistogramDisplayMode::Pdf;
    assert!(paint(&mut state, false).contains("no finite probability density"));
    state.results.analysis.histogram_state.custom_range = true;
    state.results.analysis.histogram_state.custom_min = 0.0;
    state.results.analysis.histogram_state.custom_max = 2.0;
    assert!(active_histogram_display(state.results_reads()).is_some());
}

#[test]
fn hist_empirical_cdf_reuses_a_large_sorted_population() {
    use super::super::frame_work::WorkCounts;
    let count = 100_000;
    let mut state = state_with(MonteCarloVariableMetadata {
        mean_confidence: None,
        name: "gain".to_owned(),
        samples: (0..count).map(f64::from).collect(),
        mean: (f64::from(count) - 1.0) * 0.5,
        std_dev: (f64::from(count) * f64::from(count + 1) / 12.0).sqrt(),
        min: 0.0,
        max: f64::from(count - 1),
    });
    state.results.analysis.histogram_state.mode = HistogramDisplayMode::Cdf;
    paint(&mut state, false);
    let display = active_histogram_display(state.results_reads()).unwrap();
    assert_eq!(display.cdf.as_ref().unwrap().x.len(), 200_000);
    let work = WorkCounts::reset();
    for _ in 0..3 {
        paint(&mut state, false);
        paint(&mut state, true);
        assert!(Arc::ptr_eq(
            &display,
            &active_histogram_display(state.results_reads()).unwrap()
        ));
    }
    assert_eq!(work.since().total(), 0);
}

#[test]
fn hist_source_statistics_follow_nested_edits_and_active_analysis_changes() {
    let mut state = state_with(super::tests::mc_variable("gain"));
    let mut other = state.model.simulation.retained.runs[0].analyses[0].clone();
    other.id = 2;
    state.model.simulation.retained.runs[0].add_analysis(other);
    let version = state.model.simulation.view.data_version;
    assert_eq!(
        hist_plan(state.results_reads(), "gain")
            .moments
            .unwrap()
            .mean,
        2.0
    );
    let Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. }) =
        state.model.simulation.retained.runs[0].analyses[0]
            .family_metadata
            .as_mut()
    else {
        unreachable!()
    };
    let variable = &mut variables[0];
    variable.samples = vec![10.0, 20.0, 30.0];
    variable.mean = 20.0;
    variable.std_dev = 10.0;
    variable.min = 10.0;
    variable.max = 30.0;
    assert_eq!(state.model.simulation.view.data_version, version);
    assert_eq!(
        hist_plan(state.results_reads(), "gain")
            .moments
            .unwrap()
            .mean,
        20.0
    );
    state.model.simulation.view.active_analysis_idx = Some(1);
    assert_eq!(
        hist_plan(state.results_reads(), "gain")
            .moments
            .unwrap()
            .mean,
        2.0
    );
}

#[test]
fn hist_source_yield_replacement_cannot_reuse_a_wrapped_generation() {
    let mut state = state_with(super::tests::mc_variable("gain"));
    state.model.simulation.retained.runs[0].analyses[0].family_metadata = None;
    let provenance = super::tests::provenance(&state.model.simulation.retained.runs[0]);
    let valid = super::tests::result("gain", 90.0);
    state
        .model
        .simulation
        .replace_yield_evidence(vec![valid.clone()], Some(provenance));
    let version = state.model.simulation.view.data_version;
    assert!(judges_the_run_yield(&hist_plan(
        state.results_reads(),
        "gain"
    )));
    let mut invalid = valid;
    invalid.stats.mean += 1.0;
    state
        .model
        .simulation
        .replace_yield_evidence(vec![invalid], Some(provenance));
    state.model.simulation.view.data_version = version;
    assert!(!judges_the_run_yield(&hist_plan(
        state.results_reads(),
        "gain"
    )));
}

#[test]
fn hist_source_yield_must_describe_the_displayed_monte_carlo_population() {
    let mut state = state_with(super::tests::mc_variable("gain"));
    let provenance = super::tests::provenance(&state.model.simulation.retained.runs[0]);
    let unrelated = super::tests::result("gain", 90.0);
    assert!(yield_result_is_consistent(&unrelated));
    state
        .model
        .simulation
        .replace_yield_evidence(vec![unrelated], Some(provenance));
    assert!(!judges_the_run_yield(&hist_plan(
        state.results_reads(),
        "gain"
    )));
}

#[test]
fn hist_source_yield_provenance_cannot_name_a_different_run() {
    let mut state = state_with(super::tests::mc_variable("gain"));
    let mut provenance = super::tests::provenance(&state.model.simulation.retained.runs[0]);
    provenance.source_run_id = crate::state::SimulationRun::new(99).run_id;
    state
        .model
        .simulation
        .replace_yield_evidence(vec![super::tests::result("gain", 90.0)], Some(provenance));
    assert!(
        state
            .model
            .simulation
            .yield_results_for_active_dataset()
            .is_none()
    );
}

#[test]
fn hist_source_unchanged_large_histories_do_not_repeat_population_walks() {
    use super::super::frame_work::WorkCounts;
    let mut state = state_with(MonteCarloVariableMetadata {
        mean_confidence: None,
        name: "gain".to_owned(),
        samples: vec![1.0; 100_000],
        mean: 1.0,
        std_dev: 0.0,
        min: 1.0,
        max: 1.0,
    });
    paint(&mut state, false);
    paint(&mut state, true);
    let work = WorkCounts::reset();
    for _ in 0..4 {
        assert!(
            state
                .results_reads()
                .viewer_capability(ActiveViewer::Histogram)
                .available
        );
        assert!(active_histogram(state.results_reads()).is_some());
        paint(&mut state, false);
        paint(&mut state, true);
    }
    let mut clone = state.clone();
    paint(&mut clone, false);
    paint(&mut clone, true);
    assert_eq!(work.since().total(), 0);
}

#[test]
fn hist_source_bins_follow_display_settings_and_repaired_evidence() {
    let mut state = state_with(super::tests::mc_variable("gain"));
    state.results.analysis.histogram_state.bin_count = 2;
    state.results.analysis.histogram_state.selected = Some("gain".to_owned());
    let first = active_histogram(state.results_reads()).unwrap();
    assert_eq!(first.bins.len(), 2);
    assert_eq!(first.total_count, 3);
    assert!(Arc::ptr_eq(
        &first,
        &active_histogram(state.results_reads()).unwrap()
    ));
    state.results.analysis.histogram_state.bin_count = 3;
    let rebuilt = active_histogram(state.results_reads()).unwrap();
    assert_eq!(
        rebuilt.bins.iter().map(|bin| bin.count).collect::<Vec<_>>(),
        vec![1, 1, 1]
    );
    assert!(!Arc::ptr_eq(&first, &rebuilt));
    state.results.analysis.histogram_state.custom_range = true;
    state.results.analysis.histogram_state.custom_min = 1.0;
    state.results.analysis.histogram_state.custom_max = 2.0;
    let cropped = active_histogram(state.results_reads()).unwrap();
    assert_eq!(cropped.range(), (1.0, 2.0));
    assert_eq!(cropped.overflow, 1);
    state.results.analysis.histogram_state.custom_max = f64::NAN;
    assert!(active_histogram(state.results_reads()).is_none());
    state.results.analysis.histogram_state.custom_range = false;
    state.model.simulation.retained.runs[0].analyses[0].success = false;
    assert!(!histogram_is_available(state.results_reads()));
    assert!(active_histogram(state.results_reads()).is_none());
    state.model.simulation.retained.runs[0].analyses[0].success = true;
    assert_eq!(
        active_histogram(state.results_reads()).unwrap().total_count,
        3
    );
    let Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. }) =
        state.model.simulation.retained.runs[0].analyses[0]
            .family_metadata
            .as_mut()
    else {
        unreachable!()
    };
    variables[0].samples[0] = f64::NAN;
    assert!(active_histogram(state.results_reads()).is_none());
    let Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. }) =
        state.model.simulation.retained.runs[0].analyses[0]
            .family_metadata
            .as_mut()
    else {
        unreachable!()
    };
    variables[0].samples[0] = 1.0;
    assert_eq!(
        active_histogram(state.results_reads()).unwrap().total_count,
        3
    );
}

#[test]
fn hist_source_yield_requires_matching_seed_and_ordered_samples() {
    let result = super::tests::result("gain", 90.0);
    let mut state = state_with(MonteCarloVariableMetadata {
        mean_confidence: None,
        name: "gain".to_owned(),
        samples: result.samples.clone(),
        mean: result.stats.mean,
        std_dev: result.stats.std_dev,
        min: result.stats.min,
        max: result.stats.max,
    });
    let provenance = super::tests::provenance(&state.model.simulation.retained.runs[0]);
    state
        .model
        .simulation
        .replace_yield_evidence(vec![result.clone()], Some(provenance));
    assert!(judges_the_run_yield(&hist_plan(
        state.results_reads(),
        "gain"
    )));
    let mut wrong_seed = provenance;
    wrong_seed.seed += 1;
    state
        .model
        .simulation
        .replace_yield_evidence(vec![result.clone()], Some(wrong_seed));
    assert!(!judges_the_run_yield(&hist_plan(
        state.results_reads(),
        "gain"
    )));
    let mut reordered = result;
    reordered.samples.reverse();
    reordered.trail.reverse();
    assert!(yield_result_is_consistent(&reordered));
    state
        .model
        .simulation
        .replace_yield_evidence(vec![reordered], Some(provenance));
    assert!(!judges_the_run_yield(&hist_plan(
        state.results_reads(),
        "gain"
    )));
}

#[test]
fn hist_source_moments_preserve_representable_tiny_and_large_statistics() {
    for scale in [1e-200, 1.0, 1e200] {
        let moments = moments_from_samples(&[scale, scale * 2.0, scale * 3.0]).unwrap();
        assert!(nearly_equal(moments.mean, scale * 2.0));
        assert!(nearly_equal(moments.std_dev, scale));
        assert!(!nearly_equal(moments.std_dev, 0.0));
    }
    let constant = moments_from_samples(&[f64::MAX; 4]).unwrap();
    assert_eq!(constant.mean, f64::MAX);
    assert_eq!(constant.std_dev, 0.0);
    let residual = moments_from_samples(&[1e100, 3.0, -1e100]).unwrap();
    assert!(nearly_equal(residual.mean, 1.0));
    assert!(nearly_equal(residual.std_dev, 1e100));
    let mut state = state_with(MonteCarloVariableMetadata {
        mean_confidence: None,
        name: "large".to_owned(),
        samples: vec![1e308, 1.7e308],
        mean: 1.35e308,
        std_dev: 7e307 / 2.0_f64.sqrt(),
        min: 1e308,
        max: 1.7e308,
    });
    assert!(paint(&mut state, false).contains("large"));
    assert!(paint(&mut state, true).contains("Std dev"));
}

#[test]
fn histogram_shows_retained_mean_confidence_without_inventing_legacy_limits() {
    let mut variable = super::tests::mc_variable("gain");
    let mut legacy = state_with(variable.clone());
    assert!(!paint(&mut legacy, true).contains("CI"));
    variable.mean_confidence = Some(rspice_results::monte_carlo::MonteCarloMeanConfidence {
        level_pct: 90.0,
        method: rspice_results::monte_carlo::MonteCarloMeanMethod::PercentileBootstrap {
            resamples: 2000,
            seed: 7,
        },
        successful_samples: variable.samples.len(),
        conditional_on_successful_trials: false,
        interval: rspice_results::monte_carlo::MonteCarloMeanInterval::Available {
            lower: 0.9,
            upper: 1.1,
        },
    });
    let mut state = state_with(variable);
    let text = paint(&mut state, true);
    // The level and the interval are one statement, and the estimator's own
    // name is not a number the reader acts on. Both ends read at the
    // reader's four digits, as the mean row above them does.
    for expected in ["Mean 90% CI", "0.9000 to 1.100"] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    for gone in ["Percentile bootstrap", "2000 resamples", "seed 7"] {
        assert!(!text.contains(gone), "still painted {gone}: {text}");
    }
}

/// One selection serves the histogram and the scatter sheet. Trials the
/// scatter brushed are drawn over the bars they fall in, and a bin picked in
/// the histogram becomes the scatter's selected trials; a selection made on
/// another result never marks this one.
#[test]
fn a_histogram_bin_and_a_scatter_brush_share_one_member_selection() {
    // Twenty trials, two at each of 0..9.
    let samples: Vec<f64> = (0..20).map(|trial| f64::from(trial % 10)).collect();
    let mut state = state_with(MonteCarloVariableMetadata {
        mean_confidence: None,
        name: "V(out)".to_owned(),
        samples: samples.clone(),
        mean: 4.5,
        std_dev: 2.946_898,
        min: 0.0,
        max: 9.0,
    });
    state.results.analysis.histogram_state.bin_count = 10;
    let key = {
        let simulation = &state.model.simulation;
        super::super::AnalysisPresentationKey::new(
            simulation.active_run().unwrap().dataset_id,
            simulation.active_analysis().unwrap(),
        )
    };
    assert!(paint(&mut state, false).contains("V(out)"));
    assert!(!paint(&mut state, false).contains("picked"));

    // Brushed in the scatter sheet: drawn over the histogram's bars.
    *state.results.results.session.members.on(key) = vec![3, 13, 7];
    assert!(paint(&mut state, false).contains("3 picked"));

    // Picked in the histogram: the trials the bin counts, by its edge rule.
    let histogram = active_histogram(state.results_reads()).unwrap();
    let bin = histogram.bin_of(7.0).unwrap();
    let values: Vec<Option<f64>> = samples.iter().copied().map(Some).collect();
    let rows = picked_rows(&values, &histogram, view::HistogramPick::Bin(bin));
    assert_eq!(rows, [7, 17]);
    assert!(picked_rows(&values, &histogram, view::HistogramPick::Clear).is_empty());
    *state.results.results.session.members.on(key) = rows;
    assert_eq!(state.results.results.session.members.rows_on(key), [7, 17]);
    assert!(paint(&mut state, false).contains("2 picked"));

    // Another result's selection is not this one's.
    let other = super::super::AnalysisPresentationKey::new(
        crate::product::DatasetId::new(),
        state.model.simulation.active_analysis().unwrap(),
    );
    state.results.results.session.members.on(other).push(1);
    assert!(
        state
            .results
            .results
            .session
            .members
            .rows_on(key)
            .is_empty()
    );
    assert!(!paint(&mut state, false).contains("picked"));
}

/// A measurement the project bounds reads in its own unit: its mean and
/// standard deviation in volts, its capability against the requirement, and
/// a yield whose interval is the Wilson score interval of the count.
#[test]
fn a_measured_distribution_reads_in_its_unit_against_its_requirement() {
    use crate::state::{
        FamilyMeasurementEvidence, FamilyMemberId, FamilyMemberMeasurements, SimulationRun,
        SpecEntry, SpecPointScope,
    };
    // A seeded normal sample: 400 trials about 1 V with a 40 mV spread.
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut uniform = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        ((seed >> 11) as f64 + 0.5) / (1_u64 << 53) as f64
    };
    let trials = 400;
    let values: Vec<f64> = (0..trials)
        .map(|_| {
            let (u1, u2) = (uniform(), uniform());
            1.0 + 0.04 * (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
        })
        .collect();
    let members = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            FamilyMemberMeasurements::new(
                FamilyMemberId::MonteCarloTrial {
                    index,
                    seed: 7 + index as u64,
                },
                vec![FamilyMeasurementEvidence {
                    unit: None,
                    name: "gain".to_owned(),
                    value: Some(*value),
                    passed: true,
                    error: None,
                }],
            )
        })
        .collect();
    let ordinals: Vec<f64> = (0..trials).map(|index| index as f64).collect();
    let analysis = AnalysisResult::new(1, AnalysisType::MonteCarlo, "MC").with_family_metadata(
        AnalysisResultFamilyMetadata::MonteCarlo {
            seed: 7,
            runs_requested: trials,
            runs_completed: trials,
            failures: 0,
            all_converged: true,
            variables: vec![MonteCarloVariableMetadata {
                mean_confidence: None,
                name: "RGAIN.r".to_owned(),
                mean: (trials as f64 - 1.0) / 2.0,
                std_dev: rspice_results::population::std_dev(&ordinals).expect("a spread"),
                min: 0.0,
                max: trials as f64 - 1.0,
                samples: ordinals,
            }],
            member_measurements: members,
        },
    );
    let mut run = SimulationRun::new(1);
    run.add_analysis(analysis);
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    assert!(state.model.simulation.select_run(0));
    state.model.workspace.content.specs.push(SpecEntry {
        measurement: "gain".to_owned(),
        expression: String::new(),
        min: Some(0.95),
        max: Some(1.1),
        unit: "V".to_owned(),
        scope: SpecPointScope::AllPoints,
    });
    state.results.results.session.document_presentation = Some(
        crate::results::visualization_document::VisualizationPresentationPolicy {
            significant_digits: 4,
            phase_continuous: false,
        },
    );
    state.results.analysis.histogram_state.selected = Some("gain".to_owned());

    let moments = SampleMoments::from_samples(&values).expect("finite samples");
    // The generator's own mean and spread, within what 400 draws resolve.
    assert!((moments.mean - 1.0).abs() < 0.01, "{moments:?}");
    assert!((moments.std_dev / 0.04 - 1.0).abs() < 0.1, "{moments:?}");
    let passing = values
        .iter()
        .filter(|value| (0.95..=1.1).contains(*value))
        .count();
    let (low, high) =
        rspice_results::population::wilson_interval(passing, trials).expect("an interval");
    let cpk = (1.1 - moments.mean).min(moments.mean - 0.95) / (3.0 * moments.std_dev);
    let format = crate::ui::plot::fmt_si_significant;
    let panel = paint(&mut state, true);
    for expected in [
        format(moments.mean, "V", 4),
        format(moments.std_dev, "V", 4),
        format(cpk, "", 4),
        format(100.0 * passing as f64 / trials as f64, "%", 4),
        "95 % CI (Wilson)".to_owned(),
        format!("{} to {}", format(low, "", 4), format(high, "%", 4)),
        format!("{passing} of {trials}"),
        "the project's requirement".to_owned(),
    ] {
        assert!(panel.contains(&expected), "missing {expected}: {panel}");
    }
    // The abscissa names the quantity and its unit; a count has none.
    let plot = paint(&mut state, false);
    assert!(plot.contains("gain \u{b7} V"), "{plot}");
}
