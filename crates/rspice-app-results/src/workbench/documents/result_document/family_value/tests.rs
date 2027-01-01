//! Results opened on one value of a family: the sheet that draws it, the
//! point or the trial marked, and the mark kept to the run it was made on.

use super::*;
use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisType, MonteCarloVariableMetadata,
    RetainedTrace, SimulationRun,
};
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use rspice_results::family_measurements::{
    FamilyMeasurementEvidence, FamilyMemberId, FamilyMemberMeasurements,
};
use rspice_ui_kit::raster::HeadlessContext as _;

fn measured(name: &str, value: f64) -> FamilyMeasurementEvidence {
    FamilyMeasurementEvidence {
        unit: None,
        name: name.to_owned(),
        value: Some(value),
        passed: true,
        error: None,
    }
}

/// A sweep of a divider's upper leg held in one analysis, its gain and its
/// loss measured at each of the three points.
fn swept_divider() -> AnalysisResult {
    let values = vec![1e3, 2e3, 4e3];
    let gains: Vec<f64> = values.iter().map(|r| 1e3 / (r + 1e3)).collect();
    let members = values
        .iter()
        .zip(&gains)
        .enumerate()
        .map(|(index, (value, gain))| {
            FamilyMemberMeasurements::new(
                FamilyMemberId::SweepPoint {
                    index,
                    value: *value,
                },
                vec![measured("gain", *gain), measured("loss", 1.0 - gain)],
            )
        })
        .collect();
    AnalysisResult::new(1, AnalysisType::Parametric, "Sweep")
        .with_waveforms(vec![RetainedTrace::new(
            "V(out)",
            values.clone(),
            gains,
            "#0af",
        )])
        .with_family_metadata(AnalysisResultFamilyMetadata::Parametric {
            target: "PARAM r".to_owned(),
            sweep_values: values,
            failed_points: Vec::new(),
            member_measurements: members,
        })
}

/// The samples a run keeps of `name` over its trials, beside what each trial
/// measured.
fn sampled(name: &str, samples: Vec<f64>) -> MonteCarloVariableMetadata {
    let count = samples.len() as f64;
    let mean = samples.iter().sum::<f64>() / count;
    let squares: f64 = samples.iter().map(|value| (value - mean).powi(2)).sum();
    MonteCarloVariableMetadata {
        mean_confidence: None,
        name: name.to_owned(),
        mean,
        std_dev: (squares / (count - 1.0)).sqrt(),
        min: samples.iter().copied().fold(f64::INFINITY, f64::min),
        max: samples.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        samples,
    }
}

/// Six trials that measured gain and supply current.
fn trials() -> AnalysisResult {
    let gains: Vec<f64> = (0..6).map(|index| 40.0 + f64::from(index)).collect();
    let currents: Vec<f64> = (1..=6).map(|index| 1e-3 * f64::from(index)).collect();
    let members = (0..6_usize)
        .map(|index| {
            FamilyMemberMeasurements::new(
                FamilyMemberId::MonteCarloTrial { index, seed: 7 },
                vec![
                    measured("gain", gains[index]),
                    measured("idd", currents[index]),
                ],
            )
        })
        .collect();
    AnalysisResult::new(1, AnalysisType::MonteCarlo, "Monte Carlo").with_family_metadata(
        AnalysisResultFamilyMetadata::MonteCarlo {
            seed: 7,
            runs_requested: 6,
            runs_completed: 6,
            failures: 0,
            all_converged: true,
            variables: vec![sampled("gain", gains), sampled("idd", currents)],
            member_measurements: members,
        },
    )
}

/// A session of one run for each of `analyses`, the first shown.
fn showing(analyses: Vec<AnalysisResult>) -> ResultsTestHost {
    let mut state = ResultsTestHost::default();
    let runs: Vec<SimulationRun> = analyses
        .into_iter()
        .enumerate()
        .map(|(index, analysis)| {
            let mut run = SimulationRun::new(index as u64 + 1);
            run.add_analysis(analysis);
            run
        })
        .collect();
    state.model.simulation.retained.runs = runs.into();
    assert!(state.model.simulation.select_run(0));
    state
}

fn ask(state: &mut ResultsTestHost, output: &str, row: Option<usize>) {
    show_family_value(
        &mut state.results_parts(),
        ShowFamilyValue {
            output: Some(output.to_owned()),
            row,
        },
    );
}

/// The words the Sweep sheet paints over the run shown.
fn sheet_words(state: &mut ResultsTestHost) -> Vec<String> {
    fn walk(shape: &egui::Shape, words: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => words.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, words)),
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000.0, 700.0),
        )),
        ..Default::default()
    };
    let output = ctx.run_headless(input, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            sweep::show(ui, &mut SheetContext::of(&mut state.results_parts()));
        });
    });
    let mut words = Vec::new();
    for shape in &output.shapes {
        walk(&shape.shape, &mut words);
    }
    words
}

fn names_a_selection(words: &[String]) -> bool {
    words.iter().any(|words| words.contains("r=2k selected"))
}

/// A point of a sweep opens the Sweep sheet on its value, marked, with the
/// list of the points ready to show its row. Another value drawn keeps the
/// mark; another run shows none of it, and the run it was made on shows it
/// again.
#[test]
fn a_point_opens_marked_on_the_run_it_was_read_from() {
    let mut state = showing(vec![swept_divider(), swept_divider()]);
    state.quick_frame();
    ask(&mut state, "loss", Some(1));
    let session = &state.results.results.session;
    assert_eq!(session.viewer, ResultViewer::Sweep);
    assert_eq!(session.sweep.output.as_deref(), Some("loss"));
    assert!(session.table.points);
    assert!(
        session
            .sweep
            .selected
            .is_some_and(|point| point.row == 1 && point.reveal)
    );
    assert!(names_a_selection(&sheet_words(&mut state)));

    state.results.results.session.sweep.output = Some("gain".to_owned());
    assert!(names_a_selection(&sheet_words(&mut state)));

    assert!(state.model.simulation.select_run(1));
    assert!(!names_a_selection(&sheet_words(&mut state)));
    assert!(state.model.simulation.select_run(0));
    assert!(names_a_selection(&sheet_words(&mut state)));
}

/// Plot across corners draws the value across the points and marks none, and
/// leaves the point the reader had selected as it was.
#[test]
fn a_value_across_the_points_marks_none() {
    let mut state = showing(vec![swept_divider()]);
    state.quick_frame();
    ask(&mut state, "loss", None);
    assert_eq!(state.results.results.session.viewer, ResultViewer::Sweep);
    assert_eq!(
        state.results.results.session.sweep.output.as_deref(),
        Some("loss")
    );
    assert_eq!(state.results.results.session.sweep.selected, None);
}

/// A trial opens the Histogram on its value with the trial in the selection
/// the Scatter draws too, and the run's view keeps the value: the next frame
/// draws it still.
#[test]
fn a_trial_opens_selected_on_its_distribution() {
    let mut state = showing(vec![trials()]);
    state.quick_frame();
    ask(&mut state, "IDD", Some(4));
    state.quick_frame();
    assert_eq!(state.results.results.session.viewer, ResultViewer::Hist);
    let run = state.model.simulation.active_run().expect("the run");
    let key = super::super::AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    assert_eq!(state.results.results.session.members.rows_on(key), [4]);
    let drawn = &state.results.analysis.histogram_state.selected;
    assert_eq!(drawn.as_deref(), Some("idd"));
}

/// An analysis no sheet draws the points of stays on the sheet it was on.
#[test]
fn an_analysis_of_one_point_stays_whole() {
    let lone = AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
        RetainedTrace::new("V(out)", vec![0.0, 1e-3], vec![0.0, 1.0], "#0af"),
    ]);
    let mut state = showing(vec![lone]);
    state.quick_frame();
    let before = state.results.results.session.viewer;
    ask(&mut state, "gain", Some(1));
    assert_eq!(state.results.results.session.viewer, before);
    assert_eq!(state.results.results.session.sweep.selected, None);
}
