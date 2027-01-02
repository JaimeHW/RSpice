//! Monte Carlo: every number is the sheet's. The toolbar's joint yield, the
//! Yield view's bands and rows, the Trials view's columns, order and filter,
//! the log rule, the files both views write, the inspector's two subjects, a
//! limit entered in its cell, and how long a frame of a large campaign takes.

use egui::Color32;
use rspice_simulation::monte_carlo::auto_stop::{YieldKnown, yield_known};

use super::super::histogram::{Bound, Side, histogram_model};
use super::super::raster::{
    PageGeometry, SeededCampaign, VerifyStage, limit, page_input, page_pass, refresh_verification,
    seed_monte_carlo, seed_monte_carlo_at_three_corners, seed_monte_carlo_at_two_points,
    seed_monte_carlo_campaigns, seed_monte_carlo_in_two_analyses,
    seed_monte_carlo_over_different_trials,
};
use super::model::{
    Digest, campaigns, log_axis, margin_key, sheet_columns, sheet_trials, spans_decades,
    yield_bands,
};
use super::spark::bounds_of;
use super::trials_view::{TrialSheet, trials_csv};
use super::yield_view::{columns as yield_columns, yield_csv};
use super::*;
use crate::ui::widgets::table::{TextRun, Tone, least_width};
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
        // Tall enough that every section of the inspector is drawn.
        let mut input = page_input(Vec::new());
        input.screen_rect = input.screen_rect.map(|screen| {
            egui::Rect::from_min_size(screen.min, egui::vec2(screen.width(), 4000.0))
        });
        output = Some(
            page_pass(ctx, input, |ui| {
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

/// Trials that all gave one value are one trial run again: the toolbar says
/// that nothing was varied in place of an interval, in every form but the
/// shortest two, and the specification has no interval, no capability and
/// no normality.
#[test]
fn trials_that_are_all_one_say_that_nothing_was_varied() {
    let same = (0..10)
        .map(|_| vec![("gain", "dB", Some(40.1)), ("idd", "A", Some(1.1e-3))])
        .collect();
    let harness = seeded(vec![(None, same)], ten_trial_limits());
    let sheet = sheet(&harness);
    let digest = Digest::of(sheet);
    let summary = monte_carlo_summary((sheet, &digest), &MonteCarloSpecificationGate::NotGated);
    assert_eq!(
        words(&summary),
        "Joint yield 100.0 % (10 of 10 trials) \u{b7} all trials are identical: \
         nothing was varied"
    );
    assert!(words(&summary.shorter[2]).contains("nothing was varied"));
    let facts = digest.facts(0, None).expect("the trials of the gain");
    assert!(facts.identical && facts.stats.cpk.is_none());
    assert_eq!(facts.yield_count.expect("a limit").interval, None);

    // One specification whose trials differ, and the run varied something.
    let mixed = (0..10)
        .map(|trial| {
            vec![
                ("gain", "dB", Some(41.0 + 0.1 * f64::from(trial))),
                ("idd", "A", Some(1.1e-3)),
            ]
        })
        .collect();
    let harness = seeded(vec![(None, mixed)], ten_trial_limits());
    let sheet = self::sheet(&harness);
    let digest = Digest::of(sheet);
    let summary = monte_carlo_summary((sheet, &digest), &MonteCarloSpecificationGate::NotGated);
    assert!(words(&summary).contains("95 % CI"), "{}", words(&summary));
    assert!(!digest.facts(0, None).expect("the gain").identical);
    assert!(digest.facts(1, None).expect("the current").identical);
    assert_eq!(digest.identical_words(), "Every trial gave the same value");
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

/// A plan's trials at three corners are forty trials, each one die at
/// three conditions: the toolbar's joint yield counts 32 of 40 at all 3
/// corners, the Views row says 80.0 % of 40 trials behind the failing mark,
/// and each corner's band keeps its own yield.
#[test]
fn trials_at_three_corners_are_counted_once_each() {
    use crate::workbench::docks::navigator::verify::{FlowMark, verification_flow_presentation};

    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo_at_three_corners(&mut harness.model);
    let sheet = sheet(&harness);
    let digest = Digest::of(sheet);
    let summary = monte_carlo_summary((sheet, &digest), &GATE_95);
    assert!(
        words(&summary).starts_with("Joint yield 80.0 % (32 of 40 trials at all 3 corners)"),
        "{}",
        words(&summary)
    );
    assert!(words(&summary).contains("gain yields less than 95 %"));
    let flow = verification_flow_presentation(
        &harness.model,
        &harness.state,
        VerificationPage::MonteCarlo,
    );
    assert_eq!(flow.result, "80.0 % \u{b7} 40 trials");
    assert_eq!(flow.mark, FlowMark::Problem(Problem::Failure));

    let bands = yield_bands(&harness.model, (sheet, &digest), &GATE_95);
    let joints = bands
        .iter()
        .map(|band| {
            band.facts
                .iter()
                .filter_map(|run| match run {
                    TextRun::Value(words) => Some(words.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(joints, [["100.0 %"], ["100.0 %"], ["80.0 %"]]);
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

    assert_eq!(gain.signed_margin(39.5), Some(-0.5));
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

    harness.state.verification.monte_carlo_picture =
        super::super::super::super::state::MonteCarloPicture::Quantile;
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

/// A trial opens in Results as that trial: a campaign analysis on the value
/// with the trial selected, a Corners & sweeps trial as its own analysis.
#[test]
fn a_trial_opens_in_results_as_its_member() {
    use crate::workbench::framework::requests::ShowFamilyValue;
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
    open_in_results(&mut harness.cx(), evidence, "gain");
    assert_eq!(
        harness
            .model
            .simulation
            .active_analysis()
            .map(|analysis| analysis.id),
        Some(harness.model.simulation.active_run().expect("run").analyses[evidence.analysis].id),
        "Results opens on the trial's analysis"
    );
    assert_eq!(
        harness.wb.outbox.take::<ShowFamilyValue>(),
        None,
        "no family to select it in"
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
    open_in_results(&mut family.cx(), evidence, "gain");
    assert_eq!(
        family.wb.outbox.take::<ShowFamilyValue>(),
        Some(ShowFamilyValue {
            output: Some("gain".to_owned()),
            row: Some(19),
        })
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
        .monte_carlo = Some(setup.campaign(Default::default()));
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

/// With no run the page is one line, and with a run that has no Monte Carlo
/// analysis one line and its action; with no specification to judge, one
/// line that opens Specifications.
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
    assert!(says(&output, "No run yet. Run the test to see its trials."));

    let (output, geometry) = settled(&ctx, &mut seeded(Vec::new(), Vec::new()));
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

/// Put a guard band on the plan's specification of `measurement`.
fn guard(harness: &mut FeatureHarness<SimulateFeature>, measurement: &str, band: f64) {
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let content = &mut harness.model.workspace.content;
    let mut definitions = content
        .ensure_active_plan_data(plan_id)
        .specification_definitions
        .clone();
    definitions
        .iter_mut()
        .find(|definition| definition.measurement == measurement)
        .expect("the plan limits it")
        .guard_band = Some(band);
    content.replace_active_specification_definitions(plan_id, definitions);
    refresh_verification(&mut harness.model);
}

/// A trial is judged by the limit less its guard band, so its margin and
/// how much of the limit it uses are read from there; the Limit cell keeps
/// the limit as it was written and says on hover what tightens it.
#[test]
fn a_guard_band_moves_the_margin_and_the_limit_cell_says_so() {
    let mut harness = seeded(vec![(None, ten_trials())], ten_trial_limits());
    guard(&mut harness, "gain", 1.5);
    let gain = &sheet(&harness).rows[0];
    let trials = &gain.statistics.as_ref().expect("gain").trials;
    assert!(
        !trials[0].passing && trials[9].passing,
        "41 dB fails, 41.9 dB holds"
    );
    assert_eq!(margin_key(gain, &trials[0]), -0.5, "41 dB");
    assert!(margin_key(gain, &trials[9]) > 0.0, "41.9 dB");
    assert_eq!(used_fraction(gain, 83.0), Some(0.5));
    let said = format!("{:?}", limit_runs_cell(gain));
    assert!(
        said.contains("40") && said.contains("tightened by its guard band of 1.5 dB"),
        "{said}"
    );
    let idd = format!("{:?}", limit_runs_cell(&sheet(&harness).rows[1]));
    assert!(!idd.contains("guard band"), "{idd}");
}

/// A range's two bounds each fail on their own side, and each is tagged
/// with its own comparison. A guard band moves both inwards.
#[test]
fn a_ranges_bounds_fail_outward() {
    let mut harness = seeded(
        vec![(None, ten_trials())],
        vec![limit("gain", Some(1.5), Some(2.0), "V")],
    );
    guard(&mut harness, "gain", 0.125);
    let bounds = bounds_of(&sheet(&harness).rows[0]);
    assert_eq!(
        bounds
            .iter()
            .map(|bound| (bound.side, bound.tag("V")))
            .collect::<Vec<_>>(),
        [
            (Side::Floor, "\u{2265} 1.625 V".to_owned()),
            (Side::Ceiling, "\u{2264} 1.875 V".to_owned()),
        ]
    );
}

/// Ten thousand trials of twenty specifications, half of them failing the
/// second: a frame of either view, and of the inspector of a specification
/// few or many trials fail, stays inside a frame's budget, the sheet read
/// once per revision. Alone in a debug build a frame takes a few
/// milliseconds; the bound leaves room for a loaded machine and still fails
/// a frame that walks every trial again.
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
        .map(|(index, name)| {
            let most = if index == 1 {
                2.5
            } else {
                1.995 + index as f64
            };
            limit(name, None, Some(most), "V")
        })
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

    // The inspector of two of them: its trends, the specifications that move
    // with it, its normality and the widths of its failing trials are worked
    // out once, then only drawn, and a failing trial's line only in view.
    let inspector = |harness: &mut FeatureHarness<SimulateFeature>| {
        let _ = page_pass(&ctx, page_input(Vec::new()), |ui| {
            inspect::show(ui, &mut harness.cx());
        });
    };
    for chosen in ["spec0", "spec1"] {
        harness.state.verification.monte_carlo_chosen = Some(MonteCarloChoice::Specification {
            measurement: chosen.to_owned(),
            point: None,
        });
        let start = rspice_app_state::time_compat::Instant::now();
        inspector(&mut harness);
        let first = start.elapsed().as_secs_f64() * 1000.0;
        inspector(&mut harness);
        let frames = 10;
        let start = rspice_app_state::time_compat::Instant::now();
        for _ in 0..frames {
            inspector(&mut harness);
        }
        let each = start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
        assert!(
            each < 40.0,
            "the inspector of {chosen} took {each:.2} ms a frame over 10000 trials, {first:.2} \
             ms the first"
        );
    }
}

/// Close to `want` within a part in a billion.
fn near(got: f64, want: f64) -> bool {
    (got - want).abs() <= 1.0e-9 * want.abs().max(1.0)
}

/// The rows of the ten-trial sheet: gain, then the supply current.
fn ten_trial_rows(sheet: &Sheet) -> (usize, usize) {
    let at = |name: &str| {
        sheet
            .rows
            .iter()
            .position(|row| row.measurement == name)
            .expect("a row")
    };
    (at("gain"), at("idd"))
}

/// The yield after each trial in drawn order, with the Wilson score
/// interval: k / (k + z²) under k passing trials of k, and its closed form
/// for 2 of 3. At 95 % it ends on the interval the specification's row
/// states, and both are written by one rounding.
#[test]
fn the_yield_trend_ends_on_the_interval_the_row_states() {
    let harness = seeded(vec![(None, ten_trials())], ten_trial_limits());
    let sheet = sheet(&harness);
    let (gain, _) = ten_trial_rows(sheet);
    let shown = population(sheet.rows[gain].statistics.as_ref().expect("trials"), None)
        .expect("every trial");
    let trend = explore::yield_trend(&shown, 95.0);
    assert_eq!(trend.len(), 10);
    let band = |at: usize| trend[at].band.expect("an interval");
    let z_squared = 3.841_458_820_694_125_4;
    assert!(near(trend[0].value, 100.0) && near(band(0).0, 100.0 / (1.0 + z_squared)));
    assert!(near(band(1).0, 200.0 / (2.0 + z_squared)));
    assert!(near(trend[2].value, 200.0 / 3.0), "trial 3 fails");
    assert!(near(band(2).0, 20.765_960_080_204_77));
    assert!(near(band(2).1, 93.850_805_527_960_38));
    assert_eq!(trend[9].trials, 10);
    assert!(near(trend[9].value, 80.0));
    let stated = sheet.rows[gain]
        .statistics
        .as_ref()
        .and_then(|statistics| statistics.yield_count)
        .and_then(|count| count.interval);
    assert_eq!(trend[9].band, stated);

    assert_eq!(super::interval_ends((95.683, 99.489)), ["95.7", "99.5"]);
    assert_eq!(super::interval_ends((80.14, 97.42)), ["80", "97"]);
}

/// The yield is known from the first trial after which it has stayed known
/// on one side; one that is no longer known at the last trial is not.
#[test]
fn a_yield_is_known_from_where_it_stays_known_on_one_side() {
    let (above, below) = (Some(YieldKnown::Above), Some(YieldKnown::Below));
    let after = |sides: &[Option<YieldKnown>]| {
        explore::known_since(sides.iter().enumerate().map(|(at, side)| (at + 1, *side)))
    };
    assert_eq!(
        after(&[None, above, None, above, above]),
        Some((YieldKnown::Above, 4))
    );
    assert_eq!(after(&[None, below, below]), Some((YieldKnown::Below, 2)));
    assert_eq!(after(&[above, below]), Some((YieldKnown::Below, 2)));
    assert_eq!(after(&[None, above, None]), None);
}

/// The running mean and standard deviation leave out a trial with no value,
/// and their last intervals are the Student's t and chi-square intervals of
/// every value (scipy's `t.ppf` and `chi2.ppf`).
#[test]
fn the_mean_and_spread_trends_carry_t_and_chi_square_intervals() {
    let harness = seeded(vec![(None, ten_trials())], ten_trial_limits());
    let sheet = sheet(&harness);
    let (gain, idd) = ten_trial_rows(sheet);
    let of = |row: usize| {
        population(sheet.rows[row].statistics.as_ref().expect("trials"), None).expect("every trial")
    };
    let mean = explore::mean_trend(&of(gain), 95.0);
    let last = mean.last().expect("a mean");
    assert!(near(last.value, 41.08));
    let (low, high) = last.band.expect("an interval");
    assert!(near(low, 40.449_294_788_138_104) && near(high, 41.710_705_211_861_89));
    assert!(mean[0].band.is_none(), "one value has no interval");
    let spread = explore::spread_trend(&of(gain), 95.0);
    let (low, high) = spread
        .last()
        .and_then(|last| last.band)
        .expect("an interval");
    assert!(near(low, 0.606_440_290_403_075_3) && near(high, 1.609_576_768_369_732_6));
    assert_eq!(spread[0].trials, 2, "a spread needs two values");
    let current = explore::mean_trend(&of(idd), 95.0);
    let last = current.last().expect("a mean");
    assert_eq!(last.trials, 10, "every trial read, eight with a value");
    let (low, high) = last.band.expect("an interval");
    assert!(
        (low - 1.016_590_806_278_768_5e-3).abs() < 1.0e-15
            && (high - 1.070_909_193_721_231_4e-3).abs() < 1.0e-15,
        "{low} {high}"
    );
}

/// Moves with ranks the campaign's other specifications by |r| over the
/// trials where both gave a value (numpy's Pearson r), the stronger first,
/// and counts those trials.
#[test]
fn moves_with_ranks_the_other_specifications_by_their_correlation() {
    let trials = (0..10)
        .map(|trial| {
            let x = f64::from(trial);
            let wobble = if trial % 2 == 0 { 0.5 } else { -0.5 };
            vec![
                ("a", "V", Some(x)),
                ("b", "V", Some(x + wobble)),
                ("c", "V", Some(-2.0 * x + 1.0)),
                ("d", "V", (trial != 4).then_some(f64::from(trial % 3))),
            ]
        })
        .collect();
    let limits = ["a", "b", "c", "d"]
        .map(|name| limit(name, None, Some(100.0), "V"))
        .to_vec();
    let harness = seeded(vec![(None, trials)], limits);
    let sheet = sheet(&harness);
    let digest = Digest::of(sheet);
    let at = |name: &str| {
        sheet
            .rows
            .iter()
            .position(|row| row.measurement == name)
            .expect("a row")
    };
    let partners = explore::moves_with((sheet, &digest), &digest.campaigns[0], None, at("a"));
    let order = partners
        .iter()
        .map(|partner| sheet.rows[partner.row].measurement.as_str())
        .collect::<Vec<_>>();
    assert_eq!(order, ["c", "b", "d"]);
    assert!(near(partners[0].r, -1.0));
    assert!(near(partners[1].r, 0.984_731_927_834_661_6));
    assert!(near(partners[2].r, 0.065_360_645_264_817_5));
    assert_eq!(partners[2].trials, 9, "the fifth trial gave d no value");
    assert_eq!(partners[0].trials, 10);
}

/// A histogram bar holds exactly the trials its count holds, every trial
/// with a value in one bar; the chosen trial's value is read for each row
/// of its campaign, and none where it gave no value.
#[test]
fn a_bar_holds_its_counted_trials_and_a_marked_trial_reads_each_row() {
    let harness = seeded(vec![(None, ten_trials())], ten_trial_limits());
    let sheet = sheet(&harness);
    let digest = Digest::of(sheet);
    let (gain, idd) = ten_trial_rows(sheet);
    let shown = population(sheet.rows[gain].statistics.as_ref().expect("trials"), None)
        .expect("every trial");
    let model = digest
        .facts(gain, None)
        .and_then(|facts| facts.distribution.clone())
        .expect("a histogram");
    let mut every = Vec::new();
    for (bin, count) in model.bins.counts.iter().enumerate() {
        let held = explore::bar_trials(&shown, &model, bin);
        assert_eq!(held.len(), *count, "bar {bin}");
        every.extend(held);
    }
    every.sort_unstable();
    assert_eq!(every, (0..10).collect::<Vec<_>>());

    let campaign = &digest.campaigns[0];
    let fifth = campaign.trials[4];
    let marked =
        |row: usize, trial| explore::marked_value((sheet, &digest), row, None, Some(trial));
    assert!(near(marked(gain, fifth).expect("a gain"), 41.4));
    assert!(near(marked(idd, fifth).expect("a current"), 1.04e-3));
    assert_eq!(marked(idd, campaign.trials[3]), None, "no value");
}

/// A picked bar's trials are all the Trials view lists, and the toolbar
/// says how many and where, both ends to the same decimals: `2 trials with
/// gain from 41.00 to 41.50 dB`.
#[test]
fn a_picked_bar_filters_the_trials_and_the_toolbar_says_so() {
    let mut harness = seeded(vec![(None, ten_trials())], ten_trial_limits());
    let pick = crate::workbench::state::MonteCarloPick {
        measurement: "gain".to_owned(),
        point: None,
        low: 41.0,
        high: 41.5,
        trials: vec![0, 4],
    };
    harness.state.verification.monte_carlo_pick = Some(pick.clone());
    let sheet = harness
        .model
        .simulation
        .verification_sheet()
        .expect("judged");
    let digest = Digest::of(sheet);
    let shown = TrialSheet::new(
        (sheet, &digest),
        &digest.campaigns[0],
        None,
        &harness.state.verification,
    );
    assert_eq!(shown.trials, [0, 4]);
    let summary = pick_summary(sheet, &pick, shown.trials.len());
    assert_eq!(words(&summary), "2 trials with gain from 41.00 to 41.50 dB");
    assert_eq!(summary.action, Some("Show all trials"));
    assert!(trials_view::pick_applies(
        sheet,
        &digest.campaigns[0],
        None,
        &pick
    ));
    assert!(!trials_view::pick_applies(
        sheet,
        &digest.campaigns[0],
        Some(1),
        &pick
    ));
}

/// The inspector states the normality test among the statistics, Normal
/// or Not normal with its r, and how the yield settled as the trials added
/// up.
#[test]
fn the_inspector_states_normality_and_the_trend() {
    let ctx = context();
    let mut harness = monte_carlo_app();
    let output = inspected(&ctx, &mut harness);
    assert!(says(&output, "Normality"));
    assert!(
        painted(&output).iter().any(|(words, _)| {
            (words.starts_with("Normal (r = ") || words.starts_with("Not normal (r = "))
                && words.ends_with(')')
        }),
        "a verdict with its r"
    );
    assert!(says(&output, "Against trial count"));
}

/// A bar's ends in its sentence share one prefix and one precision, its
/// unit once, and a unit set against its figure stays against it.
#[test]
fn a_bar_states_both_ends_at_one_precision() {
    assert_eq!(
        bar_ends(42.45, 42.7, "dB"),
        ("42.45".to_owned(), "42.70 dB".to_owned())
    );
    assert_eq!(
        bar_ends(1.5e5, 1.625e5, "Hz"),
        ("150.0".to_owned(), "162.5 kHz".to_owned())
    );
    assert_eq!(
        bar_ends(-0.5, 0.25, "V"),
        ("\u{2212}500.0".to_owned(), "250.0 mV".to_owned())
    );
}

/// Past a few hundred trials the trend is worked out at 256 counts spread
/// from the first trial to the last, and where the yield became known is
/// still found trial by trial: the count from which it has stayed known.
#[test]
fn a_long_trend_is_drawn_at_spread_counts_and_known_trial_by_trial() {
    let trials = (0..600)
        .map(|trial| {
            let gain = if trial < 2 { 39.5 } else { 41.0 };
            vec![("gain", "dB", Some(gain))]
        })
        .collect();
    let harness = seeded(
        vec![(None, trials)],
        vec![limit("gain", Some(40.0), None, "dB")],
    );
    let sheet = sheet(&harness);
    let shown =
        population(sheet.rows[0].statistics.as_ref().expect("trials"), None).expect("every trial");
    let trend = explore::yield_trend(&shown, 95.0);
    assert_eq!(trend.len(), 256);
    assert_eq!((trend[0].trials, trend[255].trials), (1, 600));
    let known = explore::yield_known_since(&shown, &trend, 95.0, 95.0);
    let mut since = None;
    for total in 1..=600_u64 {
        let passing = total.saturating_sub(2);
        since = match (yield_known(passing, total, 0.95, 95.0), since) {
            (Some(YieldKnown::Above), None) => Some(total as usize),
            (Some(YieldKnown::Above), held) => held,
            _ => None,
        };
    }
    let since = since.expect("known within 600 trials");
    assert!(
        !trend.iter().any(|point| point.trials == since),
        "the count falls between two drawn counts"
    );
    assert_eq!(known, Some((YieldKnown::Above, since)));
}

/// The fit's slope is spelled per the prefix of X's unit that puts its
/// figure from 1 to 1000; a unit that takes no prefix keeps its own.
#[test]
fn a_fit_slope_is_spelled_per_a_prefixed_unit() {
    assert_eq!(
        plots::slope_words(-3.195e-5, "dB", "Hz"),
        "\u{2212}31.95 dB/MHz"
    );
    assert_eq!(plots::slope_words(2.5e3, "mV", "A"), "2.500 mV/mA");
    assert_eq!(plots::slope_words(0.25, "dB", "dB"), "0.2500 dB/dB");
}

/// No column of the Yield view grows on a wide page, the Distribution column
/// among them: the spare width goes to an empty column after the last.
#[test]
fn a_wide_page_leaves_its_spare_width_past_the_last_column() {
    let ctx = context();
    let columns_at = |width: f32| {
        let mut input = page_input(Vec::new());
        input.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 900.0),
        ));
        let mut got = None;
        let _ = page_pass(&ctx, input, |ui| {
            got = Some(yield_columns(ui, &[], false));
        });
        got.expect("one pass")
    };
    let (narrow, spare) = columns_at(600.0);
    assert!(!spare);
    assert_eq!(narrow.last().map(Column::head), Some("Fails"));
    let (wide, spare) = columns_at(4000.0);
    assert!(spare);
    assert_eq!(wide.last().map(Column::head), Some(""));
    assert_eq!(least_width(&narrow), least_width(&wide), "no column grew");
}

/// Add as corner offers a trial of the test's own Monte Carlo run until a
/// corner holds it. Added, the corner is the trial as its run drew it,
/// whatever the plan's Monte Carlo setup has become since, switched on and
/// selected on Corners & sweeps, and the status line says so; the button
/// then reads Corner added. A trial of the deck's own .MC analysis is never
/// offered.
#[test]
fn add_as_corner_keeps_a_test_trial_once_and_never_a_deck_trial() {
    use crate::product::ContentDigest;
    use crate::workbench::surfaces::simulate::page_runset;
    use rspice_simulation_contract::run_setup::TestSetup;

    let ctx = context();
    let mut harness = monte_carlo_app();
    let test = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the fixture's plan")
        .id();
    harness.model.sim_setup.run_set.monte_carlo.seed = 4242;
    let kept = TestSetup::of(
        &harness.model.sim_setup,
        &harness.model.workspace.content.simulation_plan_payloads,
        test,
    )
    .and_then(|setup| {
        setup.kept(
            Some(ContentDigest::from_bytes([7; 32])),
            Vec::new(),
            Vec::new(),
        )
    })
    .expect("the test keeps its setup");
    let run = harness
        .model
        .simulation
        .active_run()
        .expect("the run")
        .run_id;
    harness
        .model
        .simulation
        .retained
        .run_by_stable_id_mut(run)
        .expect("the run is kept")
        .setup = Some(kept);
    // The plan's Monte Carlo setup has moved on since the run.
    harness.model.sim_setup.run_set.monte_carlo.seed = 1;

    let trial = sheet(&harness).rows[0]
        .statistics
        .as_ref()
        .expect("trials")
        .trials[7]
        .clone();
    assert_eq!(
        inspect::keeping(&harness.model, &trial),
        inspect::Keeping::Offered { trial: 8 }
    );
    // The page settles on its first specification before the trial is chosen.
    let _ = inspected(&ctx, &mut harness);
    harness.state.verification.monte_carlo_chosen = Some(MonteCarloChoice::Trial {
        analysis: trial.analysis,
        number: trial.index(),
    });
    let output = inspected(&ctx, &mut harness);
    assert!(says(&output, "Add as corner"), "{:?}", painted(&output));

    let sample = inspect::kept_trial(&harness.model, 8).expect("the run kept its setup");
    page_runset::add_trial_corner(&mut harness.cx(), sample).expect("the corner is added");
    let corner = harness
        .model
        .sim_setup
        .run_set
        .corners
        .last()
        .expect("the corner")
        .clone();
    assert_eq!(corner.name, "Trial 8 of Run 3");
    assert!(corner.enabled);
    let held = corner.sample.as_ref().expect("the corner holds the trial");
    assert_eq!((held.trial, held.seed, held.run), (8, 4242, run));
    assert_eq!(held.design, Some(ContentDigest::from_bytes([7; 32])));
    assert_eq!(
        page_runset::selected_corner(&harness.cx()),
        Some(corner.id.clone())
    );
    assert_eq!(
        harness
            .wb
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.as_str()),
        Some("Added the corner Trial 8 of Run 3.")
    );
    assert_eq!(
        inspect::keeping(&harness.model, &trial),
        inspect::Keeping::Kept("Trial 8 of Run 3".to_owned())
    );
    let output = inspected(&ctx, &mut harness);
    assert!(says(&output, "Corner added") && !says(&output, "Add as corner"));

    let mut deck = SimulateTestHost::harness();
    seed_monte_carlo_at_two_points(&mut deck.model);
    let trial = sheet(&deck).rows[0]
        .statistics
        .as_ref()
        .expect("trials")
        .trials[0]
        .clone();
    assert_eq!(
        inspect::keeping(&deck.model, &trial),
        inspect::Keeping::Refused(
            "A trial of the deck's own .MC analysis cannot be kept as a corner.".to_owned()
        )
    );
}
