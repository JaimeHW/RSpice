//! Contributors: the rows a fit sets out and the run of instances that
//! holds 95 %, the fit worked out once in the background and kept with the
//! run, the sentence under the method, the file, and the view's states.

use std::time::Duration;

use rspice_app_services::workbench::results_job::hold_jobs_for_tests;
use rspice_results::monte_carlo_draws::contributions::SpecificationContributions;
use rspice_results::monte_carlo_draws::{DrawDistribution, SpreadKind};

use super::super::super::raster::{VerifyStage, page_input, page_pass, seed_monte_carlo};
use super::super::model::campaigns;
use super::inspect::{drawn_pairs, method_sentence, slope_text, spread_words};
use super::*;
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

fn quantity(owner: QuantityOwner, parameter: &str, kind: VariationKind) -> DrawnQuantity {
    DrawnQuantity {
        parameter: parameter.to_owned(),
        owner,
        kind,
        distribution: DrawDistribution::Gaussian,
        spread_kind: SpreadKind::StandardDeviation,
        spread: 2.84e-3,
        percent: None,
        relative: false,
        nominal: 0.4,
    }
}

fn instance(name: &str) -> QuantityOwner {
    QuantityOwner::Instance(name.to_owned())
}

/// A specification's shares, one at a time, `None` where a quantity cannot
/// move it.
fn shares(shares: &[Option<f64>]) -> SpecificationContributions {
    SpecificationContributions {
        method: FitMethod::OneAtATime { collinear: false },
        trials: 40,
        varied: shares.iter().flatten().count(),
        quantities: shares
            .iter()
            .map(|share| {
                share.map(|share| QuantityContribution {
                    share,
                    correlation: share.sqrt(),
                    slope: 1.0,
                })
            })
            .collect(),
    }
}

/// Nine quantities against two specifications: M1's vth0 and u0, M2's vth0,
/// four small instances, a resistor's value and the circuit's tox. The
/// first specification moves most with M1, the second with M2.
fn found() -> TrialContributions {
    use VariationKind::{Mismatch, Process, Tolerance};
    TrialContributions {
        quantities: vec![
            quantity(instance("X1.M1"), "vth0", Mismatch),
            quantity(instance("X1.M1"), "u0", Mismatch),
            quantity(instance("X1.M2"), "vth0", Mismatch),
            quantity(instance("X1.M3"), "vth0", Mismatch),
            quantity(instance("X1.M4"), "vth0", Mismatch),
            quantity(instance("X1.M5"), "vth0", Mismatch),
            quantity(instance("X1.M6"), "vth0", Mismatch),
            quantity(instance("X2.R1"), "value", Tolerance),
            quantity(QuantityOwner::Global, "tox", Process),
        ],
        specifications: vec![
            shares(&[
                Some(0.40),
                Some(0.05),
                Some(0.30),
                Some(0.005),
                Some(0.005),
                Some(0.005),
                Some(0.005),
                Some(0.005),
                Some(0.15),
            ]),
            shares(&[
                Some(0.01),
                None,
                Some(0.60),
                Some(0.001),
                Some(0.001),
                Some(0.001),
                Some(0.001),
                None,
                Some(0.2),
            ]),
        ],
    }
}

/// The lines as words: an owner by name, indented under the rest and
/// marked open; a quantity after a dash; the rest by its count.
fn named(layout: &Layout, found: &TrialContributions) -> Vec<String> {
    layout
        .lines
        .iter()
        .map(|line| match line {
            Line::Owner {
                name, nested, open, ..
            } => format!(
                "{}{name}{}",
                if *nested { "  " } else { "" },
                if *open { " open" } else { "" }
            ),
            Line::Quantity { quantity, .. } => {
                format!("- {}", found.quantities[*quantity].parameter)
            }
            Line::Rest { owners, open, .. } => {
                format!("{owners} more{}", if *open { " open" } else { "" })
            }
            Line::Process { quantity } => {
                format!("process {}", found.quantities[*quantity].parameter)
            }
        })
        .collect()
}

#[test]
fn the_shortest_run_holds_ninety_five_percent() {
    assert_eq!(shortest_run(&[0.6, 0.3, 0.06, 0.03, 0.01]), 3);
    assert_eq!(shortest_run(&[0.97, 0.02, 0.01]), 1);
    assert_eq!(shortest_run(&[]), 0);
    // Nothing explained: no instance holds any of it.
    assert_eq!(shortest_run(&[0.0, 0.0]), 0);
}

#[test]
fn instances_order_by_the_chosen_share_and_the_rest_wait_under_one_row() {
    let found = found();
    let open = BTreeSet::from([owner_key(&instance("X1.M1"))]);
    let laid = layout(&found, 0, &open, false);
    assert_eq!(
        named(&laid, &found),
        [
            "X1.M1 open",
            "- vth0",
            "- u0",
            "X1.M2",
            "5 more",
            "process tox",
        ]
    );
    assert_eq!((laid.owners, laid.process), (7, 1));
    // An open owner's quantities hang from it, the line running on past
    // all but the last.
    assert!(matches!(laid.lines[1], Line::Quantity { more: true, .. }));
    assert!(matches!(laid.lines[2], Line::Quantity { more: false, .. }));

    // The rest open to every instance they hold, in order.
    let laid = layout(&found, 0, &BTreeSet::new(), true);
    assert_eq!(
        named(&laid, &found),
        [
            "X1.M1",
            "X1.M2",
            "5 more open",
            "  X1.M3",
            "  X1.M4",
            "  X1.M5",
            "  X1.M6",
            "  X2.R1",
            "process tox",
        ]
    );

    // Another specification orders the instances by its own shares.
    let laid = layout(&found, 1, &BTreeSet::new(), false);
    assert_eq!(named(&laid, &found), ["X1.M2", "6 more", "process tox"]);
}

#[test]
fn one_instance_past_the_run_shows_itself() {
    let mut found = found();
    found.quantities.truncate(4);
    found.specifications = vec![shares(&[Some(0.5), None, Some(0.45), Some(0.01)])];
    let laid = layout(&found, 0, &BTreeSet::new(), false);
    assert_eq!(named(&laid, &found), ["X1.M1", "X1.M2", "X1.M3"]);
}

/// A view's fit of `found` over no trials, for the cells and the file.
fn shown(found: TrialContributions, rows: Vec<usize>) -> Shown {
    let order = (0..rows.len()).collect();
    Shown {
        revision: 0,
        inputs: Arc::new(Inputs {
            rows,
            at_point: 40,
            trials: Vec::new(),
            draws: Vec::new(),
            set: 1,
            stamp: 2,
        }),
        found: Arc::new(found),
        order,
    }
}

#[test]
fn a_row_states_its_share_on_a_meter_or_a_dash() {
    let shown = shown(found(), vec![0, 1]);
    let laid = layout(&shown.found, 1, &BTreeSet::new(), true);
    let share = |name: &str| {
        laid.lines
            .iter()
            .find(|line| matches!(line, Line::Owner { name: owner, .. } if owner == name))
            .and_then(|line| line.share(&shown, 1))
    };
    // A resistor whose value cannot move the specification.
    assert_eq!(share("X2.R1"), None);
    assert!((share("X1.M1").expect("vth0 moves it") - 0.01).abs() < 1e-12);
    let rest = laid
        .lines
        .iter()
        .find(|line| matches!(line, Line::Rest { .. }))
        .expect("the rest");
    assert!((rest.share(&shown, 1).expect("the rest move it") - 0.014).abs() < 1e-12);

    assert_eq!(share_cell(None).text, "\u{2014}");
    assert_eq!(share_cell(Some(0.284)).text, "28.4 %");
    // Every meter of a column keeps one length: one place, however small.
    assert_eq!(share_cell(Some(0.004)).text, "0.4 %");
}

/// A group's share holds at most what its specification's fit explains:
/// each quantity's share is held at zero on its own, so many of them could
/// sum past it.
#[test]
fn a_group_holds_at_most_what_the_fit_explains() {
    let mut found = found();
    found.specifications[1].method = FitMethod::Joint {
        r_squared: 0.012,
        adjusted_r_squared: 0.011,
    };
    let shown = shown(found, vec![0, 1]);
    let laid = layout(&shown.found, 1, &BTreeSet::new(), true);
    let rest = laid
        .lines
        .iter()
        .find(|line| matches!(line, Line::Rest { .. }))
        .expect("the rest");
    assert!((rest.share(&shown, 1).expect("the rest move it") - 0.012).abs() < 1e-12);
    // One at a time, a group holds at most the whole.
    assert!((shown.explained(0) - 1.0).abs() < 1e-12);
}

#[test]
fn the_method_says_what_the_fit_explains_or_how_many_trials_a_joint_one_needs() {
    let mut fit = shares(&[Some(0.4); 10]);
    assert_eq!(
        method_sentence(&fit),
        "A joint fit needs more trials than varied parameters. Run 41 or more trials for one."
    );
    fit.varied = 366;
    assert!(method_sentence(&fit).ends_with("Run 733 or more trials for one."));
    fit.method = FitMethod::OneAtATime { collinear: true };
    assert_eq!(
        method_sentence(&fit),
        "Some varied parameters move together too closely for a joint fit to tell them apart."
    );
    fit.method = FitMethod::Joint {
        r_squared: 0.87,
        adjusted_r_squared: 0.85,
    };
    assert_eq!(
        method_sentence(&fit),
        "The fit explains 87.00 % of the variance."
    );
}

#[test]
fn a_draw_states_its_spread_and_slope_in_its_own_units() {
    let vth0 = quantity(instance("X1.M1"), "vth0", VariationKind::Mismatch);
    assert_eq!(draw_unit(&vth0), "V");
    assert_eq!(spread_words(&vth0, "V"), ("Sigma", "2.840 mV".to_owned()));
    // Gain falls 0.1982 dB for each millivolt the threshold rises.
    assert_eq!(
        slope_text(-198.2, ("dB".to_owned(), 1.0), ("V", 2.84e-3)),
        "\u{2212}0.1982 dB per mV"
    );
    let resistor = quantity(instance("X2.R1"), "value", VariationKind::Tolerance);
    assert_eq!(draw_unit(&resistor), "\u{03a9}");
    let relative = DrawnQuantity {
        relative: true,
        percent: Some(1.0),
        spread_kind: SpreadKind::HalfRange,
        ..quantity(
            QuantityOwner::Model("nch".to_owned()),
            "u0",
            VariationKind::Process,
        )
    };
    assert_eq!(draw_unit(&relative), "%");
    assert_eq!(
        spread_words(&relative, "%"),
        ("Half range", "1 %".to_owned())
    );
    assert_eq!(quantity_title(&relative), "nch \u{00b7} u0");
    assert!(is_process(&relative));
    // A model's own spread is shown by its parameter, which gives the unit.
    let device = quantity(instance("M1"), "VTO DEV", VariationKind::Mismatch);
    assert_eq!(draw_unit(&device), "V");
    assert_eq!(quantity_title(&device), "M1 \u{00b7} VTO");
}

/// `trials` trials of two quantities, M1's vth0 moving the one
/// specification three to one, M2's vth0 hardly at all.
fn synthetic(trials: usize) -> (Inputs, Vec<Vec<Option<f64>>>) {
    let x = |trial: usize| ((trial * 7919) % 101) as f32 / 100.0 - 0.5;
    let noise = |trial: usize| ((trial * 104_729) % 89) as f32 / 890.0;
    let record = MonteCarloDraws::new(
        vec![
            quantity(instance("X1.M1"), "vth0", VariationKind::Mismatch),
            quantity(instance("X1.M2"), "vth0", VariationKind::Mismatch),
        ],
        (0..trials).collect(),
        [
            (0..trials).map(x).collect::<Vec<_>>(),
            (0..trials).map(noise).collect::<Vec<_>>(),
        ],
        0,
    )
    .expect("a record of whole columns");
    let values = vec![
        (0..trials)
            .map(|trial| Some(3.0 * f64::from(x(trial)) + 0.01 * f64::from(noise(trial))))
            .collect(),
    ];
    let inputs = Inputs {
        rows: vec![0],
        at_point: trials,
        trials: (0..trials).collect(),
        draws: (0..trials).map(|row| (record.clone(), row)).collect(),
        set: 1,
        stamp: 2,
    };
    (inputs, values)
}

#[test]
fn the_fit_is_worked_out_once_in_the_background_and_kept_with_the_run() {
    let (inputs, values) = synthetic(60);
    let inputs = Arc::new(inputs);
    let cache = ContributionsCache::default();
    let mut state = ContributorsState::default();
    hold_jobs_for_tests(true);
    let first = state.fit((&cache, 7), &inputs, || values.clone());
    hold_jobs_for_tests(false);
    assert!(matches!(first, Fit::Working(None)), "{first:?}");
    let (_, job) = state.job.clone().expect("a job works it out");
    // A frame only looks at the job: it starts nothing and waits on nothing.
    let looked = state.fit((&cache, 7), &inputs, || unreachable!("one job a fit"));
    assert!(matches!(looked, Fit::Working(_)), "{looked:?}");
    job.release();
    assert!(job.wait(Duration::from_secs(60)), "the fit ends");
    let Fit::Ready(found) = state.fit((&cache, 7), &inputs, || unreachable!("one job a fit"))
    else {
        panic!("the fit was kept");
    };
    assert!(state.job.is_none());
    let kept = cache
        .get(inputs.set, inputs.stamp)
        .expect("kept with the run");
    assert!(Arc::ptr_eq(&kept, &found));
    let share = found.specifications[0].quantities[0]
        .expect("M1 moves it")
        .share;
    assert!(share > 0.99, "{share}");
    assert!(matches!(
        found.specifications[0].method,
        FitMethod::Joint { .. }
    ));

    // Another view of the run reads the fit without working it out again.
    let mut again = ContributorsState::default();
    assert!(matches!(
        again.fit((&cache, 7), &inputs, || unreachable!("kept")),
        Fit::Ready(_)
    ));
    assert!(again.job.is_none());
}

#[test]
fn another_set_of_trials_stops_the_fit_it_replaces() {
    let (first, values) = synthetic(60);
    let first = Arc::new(first);
    let (mut second, _) = synthetic(60);
    second.set = 3;
    let second = Arc::new(second);
    let cache = ContributionsCache::default();
    let mut state = ContributorsState::default();
    hold_jobs_for_tests(true);
    let _ = state.fit((&cache, 7), &first, || values.clone());
    let (_, replaced) = state.job.clone().expect("a job");
    let _ = state.fit((&cache, 7), &second, || values.clone());
    hold_jobs_for_tests(false);
    assert!(replaced.is_cancelled());
    let (_, job) = state.job.clone().expect("a job for the second set");
    assert!(job != replaced);
    job.release();
    assert!(job.wait(Duration::from_secs(60)));
    assert!(matches!(
        state.fit((&cache, 7), &second, || unreachable!("one job a fit")),
        Fit::Ready(_)
    ));
    assert!(cache.get(first.set, first.stamp).is_none());
}

/// The gain the Monte Carlo fixture measures in trial `number`.
fn fixture_gain(number: u64) -> f64 {
    match number {
        8 => 39.2,
        20 => 39.7,
        32 => 38.9,
        _ => 40.4 + ((number - 1) % 9) as f64 * 0.35,
    }
}

/// Give each trial of the fixture's run a record of what it drew: M1's
/// vth0, which the gain follows, and M2's, which it does not.
fn record_draws(harness: &mut FeatureHarness<SimulateFeature>) {
    let run = harness
        .model
        .simulation
        .active_run_mut()
        .expect("the fixture ran");
    for analysis in &mut run.data.analyses {
        let Some(number) = analysis
            .provenance()
            .and_then(|provenance| provenance.pvt_point())
            .and_then(|point| point.trial())
            .map(|trial| trial.number)
        else {
            continue;
        };
        let drawn = [
            vec![((fixture_gain(number) - 40.0) * 1e-3) as f32],
            vec![((number * 37) % 11) as f32 * 1e-4],
        ];
        analysis.monte_carlo_draws = Some(
            MonteCarloDraws::new(
                vec![
                    quantity(instance("X1.M1"), "vth0", VariationKind::Mismatch),
                    quantity(instance("X1.M2"), "vth0", VariationKind::Mismatch),
                ],
                vec![usize::try_from(number - 1).expect("a trial number")],
                drawn,
                0,
            )
            .expect("one row of each column"),
        );
    }
}

fn sheet(harness: &FeatureHarness<SimulateFeature>) -> &Sheet {
    harness
        .model
        .simulation
        .verification_sheet()
        .expect("the fixture judged its run")
}

#[test]
fn a_trial_run_alone_is_found_by_its_own_record() {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo(&mut harness.model);
    let run = harness.model.simulation.active_run().expect("ran");
    let found = campaigns(sheet(&harness));
    let before = Inputs::of(&run.analyses, sheet(&harness), &found[0], None);
    assert!(before.trials.is_empty(), "a run before records kept none");
    assert_eq!(before.at_point, 40);

    record_draws(&mut harness);
    let run = harness.model.simulation.active_run().expect("ran");
    let inputs = Inputs::of(&run.analyses, sheet(&harness), &found[0], None);
    assert_eq!(inputs.trials.len(), 40);
    assert_eq!(inputs.rows, found[0].rows);
    let values = inputs.values(sheet(&harness));
    let rows = inputs
        .draws
        .iter()
        .map(|(record, row)| (record, *row))
        .collect::<Vec<_>>();
    let fitted = trial_contributions(&rows, &values, &mut |_| true).expect("not stopped");
    let fit = &fitted.specifications[0];
    // Forty trials of two quantities are enough for a joint fit.
    assert!(
        matches!(fit.method, FitMethod::Joint { .. }),
        "{:?}",
        fit.method
    );
    assert!(fit.quantities[0].expect("M1 moves gain").share > 0.99);
    // One dB of gain for each millivolt of M1's threshold.
    assert!((fit.quantities[0].expect("M1").slope - 1000.0).abs() < 1e-3);

    // The scatter reads each trial's draw and value, failing where it does.
    let shown = Shown {
        revision: 0,
        inputs: Arc::new(inputs),
        found: Arc::new(fitted),
        order: vec![0],
    };
    let pairs = drawn_pairs((sheet(&harness), &shown), (0, false), 0);
    assert_eq!(pairs.len(), 40);
    assert_eq!(pairs.iter().filter(|(_, _, failing)| *failing).count(), 3);
    assert!(
        pairs
            .iter()
            .all(|(gain, drawn, _)| ((gain - 40.0) * 1e-3 - drawn).abs() < 1e-6)
    );

    // The file: a column of each figure per specification at full
    // precision, a row per quantity, and the method last.
    let state = ContributorsState {
        shown: Some(Arc::new(shown)),
        ..ContributorsState::default()
    };
    let text = contributors_csv(sheet(&harness), &state).expect("a fit shows");
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(
        lines[0],
        "Owner,Varied parameter,Kind,Unit,gain share (%),gain correlation,gain slope (dB per unit drawn)"
    );
    assert_eq!(lines.len(), 4);
    assert!(lines[1].starts_with("X1.M1,vth0,Mismatch,V,"));
    let slope = lines[1]
        .rsplit(',')
        .next()
        .and_then(|slope| slope.parse::<f64>().ok())
        .expect("a slope");
    assert!((slope - 1000.0).abs() < 1e-3);
    assert!(lines[3].starts_with("\"Method (fit, % explained, trials)\",,,,Joint linear fit,"));
    assert!(lines[3].ends_with(",40"));
}

/// The Monte Carlo page's Contributors view, drawn as a frame.
fn contributors_app() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    seed_monte_carlo(&mut harness.model);
    harness.open(VerificationPage::MonteCarlo);
    harness.state.verification.monte_carlo_view = MonteCarloView::Contributors;
    harness
}

fn frame(ctx: &egui::Context, harness: &mut FeatureHarness<SimulateFeature>) -> Vec<String> {
    let (output, _) = page_pass(ctx, page_input(Vec::new()), |ui| harness.draw(ui));
    let mut words = Vec::new();
    fn walk(shape: &egui::Shape, words: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => words.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, words)),
            _ => {}
        }
    }
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut words);
    }
    words
}

#[test]
fn the_view_states_why_a_run_has_no_contributors() {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let mut harness = contributors_app();
    let _ = frame(&ctx, &mut harness);
    let words = frame(&ctx, &mut harness);
    assert!(words.iter().any(|words| words == NO_RECORD), "{words:?}");
    // The segment stays for a run that cannot fill it.
    assert!(words.iter().any(|words| words == "Contributors"));
}

#[test]
fn the_view_shows_its_progress_then_its_rows() {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let mut harness = contributors_app();
    record_draws(&mut harness);
    hold_jobs_for_tests(true);
    let words = frame(&ctx, &mut harness);
    hold_jobs_for_tests(false);
    assert!(
        words.iter().any(|words| words
            == "Finding each varied parameter's share of the specification over 40 trials."),
        "{words:?}"
    );
    let (_, job) = harness
        .state
        .verification
        .monte_carlo_contributors
        .job
        .clone()
        .expect("the fit is worked out in the background");
    job.release();
    assert!(job.wait(Duration::from_secs(60)));
    let _ = frame(&ctx, &mut harness);
    let words = frame(&ctx, &mut harness);
    for shown in [
        "Varied parameter",
        "gain",
        "Devices and parts",
        "X1.M1",
        "X1.M2",
    ] {
        assert!(
            words.iter().any(|words| words.starts_with(shown)),
            "{shown}: {words:?}"
        );
    }
    let state = &harness.state.verification.monte_carlo_contributors;
    let shown = state.shown.as_ref().expect("the view shows the fit");
    let run = harness.model.simulation.active_run().expect("ran");
    let kept = run
        .contributions()
        .get(shown.inputs.set, shown.inputs.stamp)
        .expect("kept with the run");
    assert!(Arc::ptr_eq(&kept, &shown.found));
}
