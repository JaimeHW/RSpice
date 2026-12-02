//! Monte Carlo: every number is the sheet's. The toolbar's joint yield, the
//! Yield view's bands and rows, the Trials view's columns, order and filter,
//! the log rule, the files both views write, the inspector's two subjects, a
//! limit entered in its cell, and how long a frame of a large campaign takes.

use egui::Color32;

use super::super::histogram::{Bound, Side, histogram_model};
use super::super::raster::{
    PageGeometry, SeededCampaign, VerifyStage, limit, page_input, page_pass, refresh_verification,
    seed_monte_carlo, seed_monte_carlo_at_two_points, seed_monte_carlo_campaigns,
    seed_monte_carlo_in_two_analyses, seed_monte_carlo_over_different_trials,
};
use super::model::{
    Digest, campaigns, log_axis, margin, margin_key, sheet_columns, sheet_trials, spans_decades,
    yield_bands,
};
use super::spark::bounds_of;
use super::trials_view::{TrialSheet, trials_csv};
use super::yield_view::yield_csv;
use super::*;
use crate::ui::widgets::table::{TextRun, Tone};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

/// Forty trials of Corners & sweeps' Monte Carlo, judged against the plan's
/// 40 dB gain floor: three are under it.
fn monte_carlo_app() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo(&mut harness.model);
    harness.open(VerificationPage::MonteCarlo);
    harness
}

/// A harness whose run holds `campaigns`, judged against `limits`.
fn seeded(
    campaigns: Vec<SeededCampaign<'_>>,
    limits: Vec<crate::state::SpecEntry>,
) -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_campaigns(&mut harness.model, campaigns, limits);
    harness.open(VerificationPage::MonteCarlo);
    harness
}

fn sheet(harness: &FeatureHarness<SimulateFeature>) -> &Sheet {
    harness
        .model
        .simulation
        .verification_sheet()
        .expect("the fixture judged its run")
}

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx
}

fn frame(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, PageGeometry) {
    page_pass(ctx, page_input(events), |ui| harness.draw(ui))
}

fn settled(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
) -> (egui::FullOutput, PageGeometry) {
    let _ = frame(ctx, harness, Vec::new());
    let _ = frame(ctx, harness, Vec::new());
    frame(ctx, harness, Vec::new())
}

/// The inspector drawn over a settled frame of its page.
fn inspected(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
) -> egui::FullOutput {
    let _ = settled(ctx, harness);
    let mut output = None;
    for _ in 0..2 {
        output = Some(
            page_pass(ctx, page_input(Vec::new()), |ui| {
                inspect::show(ui, &mut harness.cx());
            })
            .0,
        );
    }
    output.expect("two passes")
}

fn painted(output: &egui::FullOutput) -> Vec<(String, Color32)> {
    fn walk(shape: &egui::Shape, words: &mut Vec<(String, Color32)>) {
        match shape {
            egui::Shape::Text(text) => {
                words.push((text.galley.text().to_owned(), text.fallback_color));
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, words);
                }
            }
            _ => {}
        }
    }
    let mut words = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut words);
    }
    words
}

fn says(output: &egui::FullOutput, words: &str) -> bool {
    painted(output).iter().any(|(painted, _)| painted == words)
}

const GATE_95: MonteCarloSpecificationGate =
    MonteCarloSpecificationGate::YieldAtLeast { percent: 95.0 };

/// Trials of a gain and a supply current: gain fails in trials 2 and 5,
/// current gives no value in trials 3 and 7 of ten.
fn ten_trials() -> Vec<Vec<(&'static str, &'static str, Option<f64>)>> {
    (0..10)
        .map(|trial| {
            let gain = if [2, 5].contains(&trial) {
                39.5
            } else {
                41.0 + 0.1 * trial as f64
            };
            let idd = (![3, 7].contains(&trial)).then_some(1.0e-3 + 1.0e-5 * trial as f64);
            vec![("gain", "dB", Some(gain)), ("idd", "A", idd)]
        })
        .collect()
}

fn ten_trial_limits() -> Vec<crate::state::SpecEntry> {
    vec![
        limit("gain", Some(40.0), None, "dB"),
        limit("idd", None, Some(1.2e-3), "A"),
    ]
}

fn words(summary: &Summary) -> &str {
    &summary.text
}

/// The toolbar states the joint yield with how many trials pass, then the
/// interval, and how the gate judges each specification's own yield;
/// figures bright among muted words. A row too narrow drops the interval
/// first, and keeps the count to the last.
#[test]
fn the_summary_states_the_joint_yield_its_count_and_its_interval() {
    let harness = monte_carlo_app();
    let sheet = sheet(&harness);
    let line = "Joint yield 92.5 % (37 of 40 trials) \u{00b7} 95 % CI 80\u{2013}97 %";
    let ungated = monte_carlo_summary(
        (sheet, &Digest::of(sheet)),
        &MonteCarloSpecificationGate::NotGated,
    );
    assert_eq!(words(&ungated), line);
    assert_eq!(ungated.problem, Some(Problem::Failure));
    assert!(
        ungated
            .runs
            .contains(&("92.5 %".to_owned(), SummaryInk::Figure))
    );
    assert!(
        ungated
            .runs
            .contains(&("37".to_owned(), SummaryInk::Figure))
    );
    assert_eq!(
        words(&ungated.shorter[0]),
        "Joint yield 92.5 % (37 of 40 trials)",
        "the interval goes first"
    );
    assert_eq!(
        words(ungated.shorter.last().expect("a shortest form")),
        "Joint yield 92.5 %",
    );
    assert!(
        ungated.shorter[..ungated.shorter.len() - 1]
            .iter()
            .all(|form| words(form).contains("(37 of 40")),
        "the count stays until the last form"
    );

    let gated = monte_carlo_summary(
        (sheet, &Digest::of(sheet)),
        &MonteCarloSpecificationGate::YieldAtLeast { percent: 90.0 },
    );
    assert_eq!(
        words(&gated),
        format!("{line} \u{00b7} each specification yields at least 90 %")
    );
    assert_eq!(gated.problem, None);
    let failing = monte_carlo_summary((sheet, &Digest::of(sheet)), &GATE_95);
    assert_eq!(
        words(&failing),
        format!("{line} \u{00b7} gain yields less than 95 %")
    );
    assert!(
        failing
            .runs
            .contains(&("gain yields less than 95 %".to_owned(), SummaryInk::Failing))
    );
}

/// One analysis's specifications stand in one unlabelled band; the Yield
/// view chooses its first failing row, and the inspector names it.
#[test]
fn one_campaign_at_one_point_is_one_band() {
    let ctx = context();
    let mut harness = monte_carlo_app();
    let bands = yield_bands(
        &harness.model,
        (sheet(&harness), &Digest::of(sheet(&harness))),
        &GATE_95,
    );
    assert_eq!(bands.len(), 1);
    assert_eq!(bands[0].label, "");
    assert_eq!(
        bands[0].rows,
        [model::YieldRow {
            row: 0,
            point: None
        }]
    );

    let (output, _) = settled(&ctx, &mut harness);
    assert!(says(&output, "Yield") && says(&output, "Trials"));
    assert_eq!(
        harness.state.verification.monte_carlo_chosen,
        Some(MonteCarloChoice::Specification {
            measurement: "gain".to_owned(),
            point: None,
        })
    );
    assert_eq!(
        inspect::heading(&harness.model, &harness.state.verification),
        Some(("gain".to_owned(), "Specification"))
    );
}

/// Specifications that name no analysis stand under the analysis their
/// trials measured them in, by the plan's name for it, in the order the
/// sheet first reaches it.
#[test]
fn specifications_band_by_the_analysis_their_trials_measured() {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_in_two_analyses(&mut harness.model);
    let sheet = sheet(&harness);
    assert!(
        sheet
            .rows
            .iter()
            .all(|row| row.producing_analysis.is_none())
    );
    let bands = yield_bands(&harness.model, (sheet, &Digest::of(sheet)), &GATE_95);
    let named = bands
        .iter()
        .map(|band| {
            let rows = band
                .rows
                .iter()
                .map(|at| sheet.rows[at.row].measurement.as_str())
                .collect::<Vec<_>>();
            (band.label.as_str(), rows)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        named,
        [
            ("Operating point", vec!["idd"]),
            ("AC", vec!["gain", "bandwidth"]),
        ]
    );
    assert!(
        bands
            .iter()
            .all(|band| band.rows.iter().all(|at| at.point.is_none()))
    );
}

/// Trials at two points stand in a band per point, each stating its own
/// joint yield, in the failing tone where it does not hold; the toolbar
/// counts the corners.
#[test]
fn trials_at_several_points_band_by_point_with_its_joint_yield() {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_at_two_points(&mut harness.model);
    let sheet = sheet(&harness);
    let bands = yield_bands(&harness.model, (sheet, &Digest::of(sheet)), &GATE_95);
    assert_eq!(bands.len(), 2);
    assert!(bands.iter().all(|band| band.rows.len() == 1));
    assert_ne!(bands[0].rows[0].point, bands[1].rows[0].point);
    let joint = |band: &model::YieldBand| {
        band.facts
            .iter()
            .filter_map(|run| match run {
                TextRun::Value(words) => Some(words.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(joint(&bands[0]), ["92.5 %"]);
    assert_eq!(joint(&bands[1]), ["82.5 %"]);
    assert!(
        bands[1]
            .facts
            .iter()
            .any(|run| *run == TextRun::Muted(" \u{00b7} 33 of 40".to_owned()))
    );
    assert!(bands.iter().all(|band| band.tone == Tone::Error));
    assert!(
        words(&monte_carlo_summary((sheet, &Digest::of(sheet)), &GATE_95))
            .contains("trials over 2 corners)"),
        "{}",
        words(&monte_carlo_summary((sheet, &Digest::of(sheet)), &GATE_95))
    );

    // The Trials view shows one point at a time, and its picker lists them.
    let campaigns = campaigns(sheet);
    assert_eq!(campaigns.len(), 1);
    assert_eq!(campaigns[0].points().len(), 2);
    let point = campaigns[0].points()[1];
    assert_eq!(
        sheet_trials(&campaigns[0], point, false).len(),
        40,
        "only the slow corner's trials"
    );
    assert_eq!(sheet_trials(&campaigns[0], point, true).len(), 7);
}

/// Specifications judged over different trials are campaigns apart: a band
/// each, and the toolbar states the lowest joint yield.
#[test]
fn different_trials_split_into_campaigns() {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_over_different_trials(&mut harness.model);
    let sheet = sheet(&harness);
    let campaigns = campaigns(sheet);
    assert_eq!(campaigns.len(), 2);
    assert_eq!(campaigns[0].trials.len(), 40);
    assert_eq!(campaigns[1].trials.len(), 30);
    let bands = yield_bands(&harness.model, (sheet, &Digest::of(sheet)), &GATE_95);
    assert_eq!(bands.len(), 2);
    assert!(bands.iter().all(|band| !band.label.is_empty()));
    let summary = monte_carlo_summary((sheet, &Digest::of(sheet)), &GATE_95);
    assert!(
        words(&summary).starts_with("Lowest joint yield 100.0 % \u{00b7} 2 campaigns"),
        "{}",
        words(&summary)
    );
}

/// A trial that gives no value fails its specification and is left out of
/// its statistics; the No value column and statistic show only while some
/// trial gave none, and the toolbar counts the trials that did not finish.
#[test]
fn a_trial_with_no_value_fails_and_is_counted_apart() {
    let ctx = context();
    let mut harness = seeded(vec![(None, ten_trials())], ten_trial_limits());
    let judged = sheet(&harness);
    assert!(Digest::of(judged).unfinished > 0);
    assert_eq!(Digest::of(judged).unfinished, 2);
    let idd = judged
        .rows
        .iter()
        .find(|row| row.measurement == "idd")
        .and_then(|row| row.statistics.as_ref())
        .expect("current trials");
    let shown = population(idd, None).expect("every trial");
    assert_eq!(shown.failing().len(), 2, "no value is a failure");
    assert_eq!(model::no_value(&shown), 2);
    assert_eq!(shown.distribution.count, 8, "and no statistic");
    assert!(
        words(&monte_carlo_summary(
            (judged, &Digest::of(judged)),
            &GATE_95
        ))
        .ends_with(" \u{00b7} 2 trials did not finish")
    );
    let (output, _) = settled(&ctx, &mut harness);
    assert!(says(&output, "No value"));

    let mut finished = monte_carlo_app();
    assert_eq!(Digest::of(sheet(&finished)).unfinished, 0);
    let (output, _) = settled(&ctx, &mut finished);
    assert!(!says(&output, "No value"));
}

/// The Trials view's columns put the specification the most trials fail
/// first, and those as many fail in the sheet's order; a hidden one leaves
/// the view and its file.
#[test]
fn the_columns_put_the_most_failing_specifications_first_and_hide_on_request() {
    let trials = (0..10)
        .map(|trial| {
            vec![
                (
                    "offset",
                    "V",
                    Some(if trial == 2 { 3.0e-3 } else { 1.0e-3 }),
                ),
                ("gain", "dB", Some(if trial > 6 { 39.0 } else { 41.0 })),
                ("idd", "A", Some(if trial == 5 { 2.0e-3 } else { 1.0e-3 })),
            ]
        })
        .collect();
    let harness = seeded(
        vec![(None, trials)],
        vec![
            limit("offset", None, Some(2.0e-3), "V"),
            limit("gain", Some(40.0), None, "dB"),
            limit("idd", None, Some(1.2e-3), "A"),
        ],
    );
    let sheet = sheet(&harness);
    let digest = Digest::of(sheet);
    let campaign = &digest.campaigns[0];
    let named = |rows: Vec<usize>| {
        rows.into_iter()
            .map(|row| sheet.rows[row].measurement.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        named(sheet_columns((sheet, &digest), campaign, None, &[])),
        ["gain", "offset", "idd"],
        "three trials fail gain; one each offset and idd, in the sheet's order"
    );
    assert_eq!(
        named(sheet_columns(
            (sheet, &digest),
            campaign,
            None,
            &["offset".to_owned()]
        )),
        ["gain", "idd"]
    );

    let mut session = VerificationSessionState {
        monte_carlo_hidden: vec!["idd".to_owned()],
        ..VerificationSessionState::default()
    };
    let shown = TrialSheet::new((sheet, &digest), campaign, None, &session);
    let csv = trials_csv(&shown);
    let lines = csv.split("\r\n").collect::<Vec<_>>();
    assert_eq!(lines[0], "Trial,gain (dB),offset (V)");
    assert_eq!(lines[1], "Limit,\u{2265} 40 dB,\u{2264} 2 mV");
    assert_eq!(lines[2], "1,41,0.001");
    assert_eq!(
        lines.len(),
        2 + 10 + 1,
        "a line per trial and the last break"
    );

    session.monte_carlo_failing_only = true;
    let failing = TrialSheet::new((sheet, &digest), campaign, None, &session);
    assert_eq!(failing.trials, [2, 5, 7, 8, 9]);
    assert_eq!(
        trials_csv(&failing).split("\r\n").nth(2),
        Some("3,41,0.003")
    );
}

/// Sorting by a specification puts the trials with no value first, then
/// the failing ones, then the passing ones by their margin, the narrowest
/// first. A margin is spelled in its value's resolution and prefix, signed.
#[test]
fn a_margin_sorts_failing_trials_first_and_is_signed() {
    let harness = seeded(vec![(None, ten_trials())], ten_trial_limits());
    let sheet = sheet(&harness);
    let gain = &sheet.rows[0];
    let idd = &sheet.rows[1];
    let gain_trials = &gain.statistics.as_ref().expect("gain").trials;
    let idd_trials = &idd.statistics.as_ref().expect("idd").trials;
    assert_eq!(margin_key(idd, &idd_trials[3]), f64::NEG_INFINITY);
    assert!(margin_key(gain, &gain_trials[2]) < 0.0);
    assert!(margin_key(gain, &gain_trials[0]) < margin_key(gain, &gain_trials[9]));
    assert!(margin_key(gain, &gain_trials[2]) < margin_key(gain, &gain_trials[0]));

    assert_eq!(margin(gain, 39.5), Some(-0.5));
    assert_eq!(difference_text(-0.8, 39.2, "dB"), "\u{2212}0.8 dB");
    assert_eq!(difference_text(40.0e-6, 1.16e-3, "A"), "+40 \u{b5}A");
}

/// A quantity whose values are all positive and span more than two decades
/// is drawn on a log axis, and its capability is not stated; one that
/// reaches zero or below never is.
#[test]
fn values_over_decades_are_drawn_on_a_log_axis() {
    assert!(spans_decades([1.0e-9, 5.0e-8, 4.0e-7]));
    assert!(!spans_decades([1.0, 20.0, 99.0]));
    assert!(
        !spans_decades([0.0, 1.0e-6, 1.0e-3]),
        "zero has no logarithm"
    );
    assert!(!spans_decades([-1.0e-3, 1.0e-6, 1.0]));

    let trials = (0..20)
        .map(|trial| {
            vec![
                ("leak", "A", Some(1.0e-9 * 10f64.powf(trial as f64 / 6.0))),
                ("gain", "dB", Some(41.0 + 0.1 * trial as f64)),
            ]
        })
        .collect();
    let harness = seeded(
        vec![(None, trials)],
        vec![
            limit("leak", None, Some(1.0e-6), "A"),
            limit("gain", Some(40.0), None, "dB"),
        ],
    );
    let sheet = sheet(&harness);
    assert!(log_axis(&sheet.rows[0]));
    assert!(!log_axis(&sheet.rows[1]));
    let csv = yield_csv(&harness.model, (sheet, &Digest::of(sheet)), &GATE_95);
    let lines = csv.split("\r\n").collect::<Vec<_>>();
    let cpk = |line: &str| line.split(',').nth(13).map(str::to_owned);
    assert_eq!(lines[0].split(',').nth(13), Some("Cpk"));
    assert_eq!(
        cpk(lines[1]),
        Some(String::new()),
        "no Cpk for a log quantity"
    );
    assert_ne!(cpk(lines[2]), Some(String::new()));
}

/// The Yield view's file states every row at full precision, under a head
/// naming each column.
#[test]
fn the_yield_file_states_each_row_in_full() {
    let harness = monte_carlo_app();
    let sheet = sheet(&harness);
    let csv = yield_csv(&harness.model, (sheet, &Digest::of(sheet)), &GATE_95);
    let lines = csv.split("\r\n").collect::<Vec<_>>();
    assert_eq!(
        lines[0],
        "Specification,Limit,Unit,Trials,Passing,Yield (%),CI low (%),CI high (%),Mean,\
         Std dev,Median,Minimum,Maximum,Cpk,Fails,No value"
    );
    let fields = lines[1].split(',').collect::<Vec<_>>();
    assert_eq!(
        &fields[..6],
        ["gain", "\u{2265} 40 dB", "dB", "40", "37", "92.5"]
    );
    let statistics = &sheet.rows[0]
        .statistics
        .as_ref()
        .expect("trials")
        .distribution;
    assert_eq!(fields[8], statistics.mean.to_string());
    assert_eq!(fields[11], "38.9");
    assert_eq!(&fields[14..], ["3", "0"]);
    assert_eq!(lines.len(), 3);
}

/// A chosen specification states its statistics and its failing trials; a
/// trial chosen there states every specification it was judged by, failing
/// first, with its margin and its seed.
#[test]
fn the_inspector_states_a_specification_or_a_trial() {
    let ctx = context();
    let mut harness = monte_carlo_app();
    let output = inspected(&ctx, &mut harness);
    for words in [
        "Distribution",
        "Histogram",
        "Quantile",
        "Statistics",
        "Median",
        "Mean to limit",
        "Failing trials",
        "Trial 8",
        "Campaign",
    ] {
        assert!(says(&output, words), "{words}");
    }
    assert!(!says(&output, "No value"));

    harness.state.verification.monte_carlo_quantile = true;
    let output = inspected(&ctx, &mut harness);
    assert!(says(&output, "Normal population"));

    let trial = &sheet(&harness).rows[0]
        .statistics
        .as_ref()
        .expect("trials")
        .trials[7];
    harness.state.verification.monte_carlo_chosen = Some(MonteCarloChoice::Trial {
        analysis: trial.analysis,
        number: trial.index(),
    });
    assert_eq!(
        inspect::heading(&harness.model, &harness.state.verification),
        Some(("Trial 8".to_owned(), "Monte Carlo trial"))
    );
    let output = inspected(&ctx, &mut harness);
    for words in [
        "Open in Results",
        "Failing",
        "Margin",
        "gain",
        "Trial",
        "Seed",
    ] {
        assert!(says(&output, words), "{words}");
    }
    assert!(!says(&output, "Passing"), "the one specification fails");
}

/// The Trials view draws its sheet under the Statistics rows, and a trial's
/// row chooses it.
#[test]
fn the_trials_view_shows_the_trials_and_chooses_one() {
    let ctx = context();
    let mut harness = monte_carlo_app();
    harness.state.verification.monte_carlo_view = MonteCarloView::Trials;
    let (output, _) = settled(&ctx, &mut harness);
    for words in [
        "Statistics",
        "Limit",
        "Distribution",
        "Mean",
        "Fails",
        "Columns",
        "Failing only",
    ] {
        assert!(says(&output, words), "{words}");
    }
    harness.state.verification.monte_carlo_failing_only = true;
    let (output, _) = settled(&ctx, &mut harness);
    assert!(says(&output, "8") && says(&output, "32"));
    assert!(!says(&output, "No value"));
}

/// Nothing chosen, the Yield view chooses the first row whose yield does
/// not hold, else the first; a row the reader picked stays picked.
#[test]
fn nothing_chosen_chooses_the_first_failing_row_else_the_first() {
    let ctx = context();
    let selected = |harness: &FeatureHarness<SimulateFeature>| {
        harness
            .state
            .verification
            .monte_carlo_table
            .selected_key()
            .cloned()
    };
    let key = |row: usize| RowKey::Number(model::YieldRow { row, point: None }.key());
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_over_different_trials(&mut harness.model);
    harness.open(VerificationPage::MonteCarlo);
    assert_eq!(selected(&harness), None);
    let _ = settled(&ctx, &mut harness);
    assert_eq!(
        selected(&harness),
        Some(key(0)),
        "every yield holds: the first row"
    );

    super::super::raster::set_limits(
        &mut harness.model,
        vec![
            limit("gain", Some(40.0), None, "dB"),
            limit("idd", None, Some(0.85e-3), "A"),
        ],
    );
    harness.state.verification.monte_carlo_table.selection = None;
    harness.state.verification.monte_carlo_chosen = None;
    let _ = settled(&ctx, &mut harness);
    assert_eq!(
        selected(&harness),
        Some(key(1)),
        "the supply current fails its ceiling"
    );
    assert_eq!(
        harness.state.verification.monte_carlo_chosen,
        Some(MonteCarloChoice::Specification {
            measurement: "idd".to_owned(),
            point: None,
        })
    );

    harness.state.verification.monte_carlo_table.selection =
        Some(crate::ui::widgets::table::Selection {
            row: 0,
            key: Some(key(0)),
            column: None,
        });
    let _ = settled(&ctx, &mut harness);
    assert_eq!(selected(&harness), Some(key(0)));
}

/// A trial opens in Results as that trial: a campaign analysis narrowed to
/// its member, a Corners & sweeps trial as its own analysis.
#[test]
fn a_trial_opens_in_results_as_its_member() {
    let mut harness = monte_carlo_app();
    let statistics = sheet(&harness).rows[0].statistics.clone().expect("trials");
    let trial = &statistics.trials[19];
    assert_eq!(inspect::trial_title(trial), "Trial 20");
    let run = harness.model.simulation.active_run().expect("run");
    let evidence = trial_evidence(run, trial).expect("the trial is in the run");
    let number = run.analyses[evidence.analysis]
        .provenance()
        .and_then(|provenance| provenance.pvt_point()?.trial())
        .map(|trial| trial.number);
    assert_eq!(
        (number, evidence.sample),
        (Some(20), None),
        "trial 20 is an analysis of its own, opened whole"
    );
    open_in_results(&mut harness.cx(), evidence);
    assert_eq!(
        harness
            .model
            .simulation
            .active_analysis()
            .map(|analysis| analysis.id),
        Some(harness.model.simulation.active_run().expect("run").analyses[evidence.analysis].id),
        "Results opens on the trial's analysis"
    );
    assert!(
        harness
            .wb
            .outbox
            .take::<crate::workbench::framework::requests::SetFamilyFilter>()
            .is_none(),
        "no family to narrow"
    );

    let mut family = SimulateTestHost::harness();
    seed_monte_carlo_over_different_trials(&mut family.model);
    let statistics = sheet(&family).rows[0].statistics.clone().expect("trials");
    let evidence = trial_evidence(
        family.model.simulation.active_run().expect("run"),
        &statistics.trials[19],
    )
    .expect("the trial is a member of its family");
    assert_eq!(evidence.sample, Some(19));
    open_in_results(&mut family.cx(), evidence);
    assert_eq!(
        family
            .wb
            .outbox
            .take::<crate::workbench::framework::requests::SetFamilyFilter>()
            .map(|filter| filter.0),
        Some("sample = 20".to_owned())
    );
    assert_eq!(
        harness.wb.workspace,
        crate::workbench::state::Workspace::Results
    );
}

/// The Trials view shows one point's trials at a time and offers the points
/// in the toolbar; the Yield view states every point and offers none, and
/// neither offers a choice over trials at one point.
#[test]
fn only_the_trials_view_offers_a_point() {
    let ctx = context();
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_at_two_points(&mut harness.model);
    harness.open(VerificationPage::MonteCarlo);
    let statistics = sheet(&harness).rows[0].statistics.as_ref().expect("trials");
    let count = |point| {
        population(statistics, point)
            .and_then(|shown| shown.yield_count)
            .map(|count| (count.passing, count.total))
    };
    assert_eq!(count(Some(0)), Some((37, 40)));
    assert_eq!(count(Some(1)), Some((33, 40)));

    let (_, geometry) = settled(&ctx, &mut harness);
    assert!(
        geometry.one("toolbar.run").is_none(),
        "Yield states every point"
    );
    harness.state.verification.monte_carlo_view = MonteCarloView::Trials;
    let (_, geometry) = settled(&ctx, &mut harness);
    assert!(geometry.one("toolbar.run").is_some(), "a point select");

    let mut one = monte_carlo_app();
    one.state.verification.monte_carlo_view = MonteCarloView::Trials;
    let (_, geometry) = settled(&ctx, &mut one);
    assert!(geometry.one("toolbar.run").is_none());
}

/// With nothing chosen, the inspector states each campaign the sheet's
/// statistics came from; two analyses of one label are told apart by the
/// point each ran at, and one campaign is simply the campaign.
#[test]
fn the_campaigns_behind_the_statistics_are_named_by_their_points() {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_at_two_points(&mut harness.model);
    let sheet_now = sheet(&harness);
    let judged_by = Digest::of(sheet_now).campaigns;
    let campaigns = campaign_facts(&harness.model, &judged_by, Some("12.4 s"), None);
    let titles = campaigns
        .iter()
        .map(|campaign| campaign.title.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        titles,
        [0, 1].map(|point| format!(
            "Monte Carlo \u{00b7} {}",
            point_name(&sheet_now.points[point])
        ))
    );
    assert_eq!(
        campaigns[0].rows,
        [
            ("Trials", "40 of 40"),
            ("Seed", "6699"),
            ("Sampling", "Pseudo-random"),
            ("Duration", "12.4 s"),
        ]
        .map(|(label, value)| (label.to_owned(), value.to_owned()))
    );
    assert_eq!(
        campaign_facts(&harness.model, &judged_by, None, Some(&[0])).len(),
        1,
        "a specification's own campaign"
    );

    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo(&mut harness.model);
    let judged_by = Digest::of(sheet(&harness)).campaigns;
    let stated = |harness: &FeatureHarness<SimulateFeature>| {
        campaign_facts(&harness.model, &judged_by, None, None)
            .into_iter()
            .map(|campaign| (campaign.title, campaign.rows))
            .collect::<Vec<_>>()
    };
    let rows = |rows: &[(&str, &str)]| {
        rows.iter()
            .map(|(label, value)| ((*label).to_owned(), (*value).to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        stated(&harness),
        [(
            "Campaign".to_owned(),
            rows(&[("Trials", "40 of 40"), ("Seed", "6699")])
        )],
        "a Corners & sweeps run's trials, read from the run"
    );
    // A run that kept its campaign says how its trials were drawn, by the
    // name the Monte Carlo setup gives the method.
    let setup = rspice_simulation_contract::run_set::MonteCarloSetup {
        method: rspice_simulation_contract::run_set::SamplingMethod::LatinHypercube,
        seed: 6699,
        ..Default::default()
    };
    harness.model.simulation.retained.runs[0]
        .facts
        .get_or_insert_with(Default::default)
        .monte_carlo = Some(setup.campaign(String::new()));
    assert_eq!(
        stated(&harness),
        [(
            "Campaign".to_owned(),
            rows(&[
                ("Trials", "40 of 40"),
                ("Seed", "6699"),
                ("Sampling", "Latin hypercube")
            ])
        )]
    );
    assert!(campaign_facts(&SimulateTestHost::harness().model, &[], None, None).is_empty());
}

/// A limit and a tick state a quantity the way the values beside them do:
/// the SI prefix on the unit, one space in front of it.
#[test]
fn a_limit_and_a_tick_are_spelled_like_the_values_beside_them() {
    let mut harness = monte_carlo_app();
    let limit = super::super::raster::limit;
    super::super::raster::set_limits(
        &mut harness.model,
        vec![
            limit("bw", Some(10.0e6), None, "Hz"),
            limit("idd", None, Some(1.2e-3), "A"),
            limit("gain", Some(40.0), None, "dB"),
            limit("pm", Some(45.0), None, "deg"),
            limit("tsettle", None, Some(2.0e-6), "s"),
            limit("vout", Some(1.62), Some(1.98), "V"),
            limit("vbias", None, None, "V"),
        ],
    );
    refresh_verification(&mut harness.model);
    assert_eq!(
        sheet(&harness)
            .rows
            .iter()
            .map(limit_text)
            .collect::<Vec<_>>(),
        [
            "\u{2265} 10 MHz",
            "\u{2264} 1.2 mA",
            "\u{2265} 40 dB",
            "\u{2265} 45 deg",
            "\u{2264} 2 \u{b5}s",
            "1.62 V \u{2026} 1.98 V",
            "",
        ]
    );
    assert_eq!(super::super::histogram::tick_text(38.0, 0.5, "dB"), "38 dB");
    assert_eq!(
        super::super::histogram::tick_text(10.0e6, 2.0e6, "Hz"),
        "10 MHz"
    );
    assert_eq!(format_value(38.9, "dB"), "38.9 dB");
}

/// Open `harness`'s gain limit cell on `text` and press Enter in it.
fn type_limit(
    ctx: &egui::Context,
    mut harness: FeatureHarness<SimulateFeature>,
    text: &str,
) -> FeatureHarness<SimulateFeature> {
    let seed = limit_text(&sheet(&harness).rows[0]);
    harness.state.verification.yield_limit_draft = Some(YieldLimitDraft {
        output: "gain".to_owned(),
        text: text.to_owned(),
        seed,
        focus: true,
    });
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [Vec::new(), vec![enter]] {
        let _ = frame(ctx, &mut harness, events);
    }
    harness
}

/// Enter applies a typed limit to the plan with a receipt and closes the
/// cell. Words, or a range turned upside down, leave the plan as it was, say
/// why under the toolbar, and keep the cell open on what was typed.
#[test]
fn a_limit_typed_into_its_cell_is_the_plans_on_enter() {
    let mut harness = monte_carlo_app();
    let plan_id = verification_plan_id(&harness.model).expect("default plan");
    let ctx = context();
    let gain = |harness: &FeatureHarness<SimulateFeature>| {
        harness
            .model
            .workspace
            .content
            .active_specs(plan_id)
            .iter()
            .find(|spec| spec.measurement == "gain")
            .map(|spec| (spec.min, spec.max))
    };

    harness = type_limit(&ctx, harness, "\u{2265} 41 dB");
    assert_eq!(gain(&harness), Some((Some(41.0), None)));
    assert_eq!(harness.state.verification.yield_limit_draft, None);
    assert_eq!(harness.state.verification.action_problem, None);
    assert!(
        harness.model.log_buffer.entries().any(|entry| entry
            .message
            .contains("Set the limit of gain to \u{2265} 41 dB.")),
        "the plan's receipt states the edit"
    );
    refresh_verification(&mut harness.model);
    assert_eq!(
        sheet(&harness).rows[0]
            .statistics
            .as_ref()
            .and_then(|statistics| statistics.yield_count)
            .map(|count| count.passing),
        Some(28)
    );

    for text in ["forty", "41 \u{2026} 40.5"] {
        harness = type_limit(&ctx, harness, text);
        assert_eq!(gain(&harness), Some((Some(41.0), None)), "{text}");
        let problem = harness
            .state
            .verification
            .action_problem
            .clone()
            .expect("the refusal is stated");
        assert!(problem.contains("limit of gain was not set"), "{problem}");
        let draft = harness
            .state
            .verification
            .yield_limit_draft
            .clone()
            .expect("the cell stays open");
        assert_eq!(draft.text, text);
    }
}

/// With no Monte Carlo analysis the page is one line and its action; with
/// no specification to judge, one line that opens Specifications.
#[test]
fn no_monte_carlo_analysis_is_one_line_and_its_action() {
    let ctx = context();
    let mut harness = SimulateTestHost::harness();
    harness.open(VerificationPage::MonteCarlo);
    let (output, geometry) = settled(&ctx, &mut harness);
    let toolbar = geometry.one("toolbar").expect("toolbar");
    let empty = geometry.one("empty").expect("one line");
    assert_eq!(empty.top(), toolbar.bottom());
    assert!(geometry.one("table.head").is_none());
    assert!(says(&output, "This run has no Monte Carlo trials."));
    assert!(says(&output, "Set up Monte Carlo"));

    let mut harness = monte_carlo_app();
    super::super::raster::set_limits(&mut harness.model, Vec::new());
    let (output, geometry) = settled(&ctx, &mut harness);
    assert!(geometry.one("table.head").is_none());
    assert!(says(
        &output,
        "No specification measures this run's Monte Carlo trials."
    ));
}

/// The bins put the limit on an edge and keep every sample; a bar's failing
/// part counts the trials the sheet failed, not the samples under the line.
#[test]
fn the_histogram_counts_the_sheets_failing_trials() {
    let harness = monte_carlo_app();
    let statistics = sheet(&harness).rows[0].statistics.as_ref().expect("trials");
    let shown = population(statistics, None).expect("every trial");
    let model = histogram_model(&shown.samples(), &[FLOOR_40]).expect("forty samples bin");
    assert_eq!(model.counts.iter().sum::<usize>(), 40);
    assert_eq!(model.failing.iter().sum::<usize>(), 3);
    assert!(
        model.edges.iter().any(|edge| (edge - 40.0).abs() < 1.0e-9),
        "the limit is an edge: {:?}",
        model.edges
    );
    assert!(model.axis.0 <= model.mean - 3.0 * model.std_dev);
    assert!(model.axis.1 >= model.mean + 3.0 * model.std_dev);

    // A trial the sheet failed above the line is counted as failing.
    let guarded = histogram_model(&[(40.5, false), (41.0, true), (41.5, true)], &[FLOOR_40])
        .expect("three samples bin");
    assert_eq!(guarded.failing.iter().sum::<usize>(), 1);
    assert!(histogram_model(&[(f64::NAN, true)], &[FLOOR_40]).is_none());

    // A limit at the edge of the numbers is left off an axis that could not
    // reach it, rather than asked for more bins than there are.
    let samples = [(40.5, true), (41.0, true), (41.5, true)];
    for value in [f64::MAX, f64::MIN] {
        let far = Bound {
            value,
            side: Side::Ceiling,
        };
        let model = histogram_model(&samples, &[far]).expect("three samples bin");
        assert_eq!(model.counts.iter().sum::<usize>(), 3);
        assert!(model.limits.is_empty(), "{:?}", model.limits);
        assert!(model.edges.iter().all(|edge| edge.is_finite()));
    }
    assert!(histogram_model(&[(f64::MAX, true), (f64::MIN, true)], &[]).is_none());
}

const FLOOR_40: Bound = Bound {
    value: 40.0,
    side: Side::Floor,
};

/// A range's two bounds each fail on their own side, and each is tagged
/// with its own comparison.
#[test]
fn a_ranges_bounds_fail_outward() {
    let bounds = bounds_of(&SpecificationComparison::Range {
        minimum: 1.62,
        maximum: 1.98,
    });
    assert_eq!(
        bounds
            .iter()
            .map(|bound| (bound.side, bound.tag("V")))
            .collect::<Vec<_>>(),
        [
            (Side::Floor, "\u{2265} 1.62 V".to_owned()),
            (Side::Ceiling, "\u{2264} 1.98 V".to_owned()),
        ]
    );
}

/// Ten thousand trials of twenty specifications: a frame of either view
/// stays inside a frame's budget, the sheet read once per revision. Alone in
/// a debug build a frame takes a few milliseconds; the bound leaves room for
/// a loaded machine and still fails a frame that walks every trial again.
#[test]
fn a_large_campaign_draws_inside_a_frame() {
    let names = (0..20)
        .map(|index| format!("spec{index}"))
        .collect::<Vec<_>>();
    let trials = (0..10_000)
        .map(|trial| {
            names
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    let wobble = ((trial * 7919 + index * 104_729) % 1000) as f64 / 1000.0;
                    (name.as_str(), "V", Some(1.0 + index as f64 + wobble))
                })
                .collect()
        })
        .collect();
    let limits = names
        .iter()
        .enumerate()
        .map(|(index, name)| limit(name, None, Some(1.995 + index as f64), "V"))
        .collect();
    let ctx = context();
    let mut harness = seeded(vec![(None, trials)], limits);
    for view in [MonteCarloView::Yield, MonteCarloView::Trials] {
        harness.state.verification.monte_carlo_view = view;
        let _ = settled(&ctx, &mut harness);
        let frames = 10;
        let start = rspice_app_state::time_compat::Instant::now();
        for _ in 0..frames {
            let _ = frame(&ctx, &mut harness, Vec::new());
        }
        let each = start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
        assert!(
            each < 40.0,
            "{view:?} took {each:.2} ms a frame over 10000 trials of 20 specifications"
        );
    }
}
