//! Monte Carlo statistics: the yield judge's numbers and the gate's count.

use super::*;
use crate::population::wilson_interval;
use crate::provenance::AnalysisResultTrial;
use crate::specification::MonteCarloSpecificationGate;
use crate::verification::{Acceptance, CellStatus, JointYield};
use crate::yield_analysis::{judge_monte_carlo, judge_monte_carlo_trials};

/// A capability counts the standard deviations to the limit the trials are
/// judged by, so a guard band takes its share of them.
#[test]
fn a_capability_is_stated_to_the_limit_its_guard_band_leaves() {
    let gain = entry("gain", Some(40.0), None, "dB");
    let specifications = vec![governed(&gain, |definition| {
        definition.guard_band = Some(1.5);
    })];
    let trials = monte_carlo(
        None,
        4_000,
        &[("gain", &[Some(42.0), Some(41.0), Some(45.0), Some(43.0)])],
    );
    let judged = judge_monte_carlo(&trials, &specifications);
    let run = history(vec![trials]);
    let sheet = build(&specifications, &SpecificationPolicy::default(), &run, None);
    let statistics = sheet.rows[0].statistics.as_ref().expect("four trials");
    let count = statistics.yield_count.expect("a limited row has a yield");
    assert_eq!((count.passing, count.total), (3, 4));
    let spread = &statistics.distribution;
    let capability = (spread.mean - 41.5) / (3.0 * spread.std_dev);
    let stated = spread.cpk.expect("a limited row has a capability");
    assert!((stated - capability).abs() < 1e-12, "{stated}");
    assert_eq!(format!("{spread:?}"), format!("{:?}", judged[0].stats));
}

/// The statistics a row states are the yield judge's, number for number:
/// the trial that did not converge is a failing trial with no value.
#[test]
fn yield_statistics_are_the_yield_judges() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let trials = monte_carlo(
        None,
        4_000,
        &[(
            "gain",
            &[Some(42.0), Some(39.0), None, Some(45.0), Some(41.0)],
        )],
    );
    let judged = judge_monte_carlo(&trials, &specifications);
    let run = history(vec![trials]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let statistics = sheet.rows[0]
        .statistics
        .as_ref()
        .expect("the row has trials");
    let judged = &judged[0];
    assert_eq!(
        format!("{:?}", statistics.distribution),
        format!("{:?}", judged.stats)
    );
    assert_eq!(statistics.samples(), judged.samples);
    let trail = statistics
        .trials
        .iter()
        .map(|trial| trial.passing)
        .collect::<Vec<_>>();
    assert_eq!(trail, judged.trail);
    let count = statistics.yield_count.expect("a limited row has a yield");
    assert_eq!(
        (count.passing, count.total),
        (judged.pass_count, judged.total_runs)
    );
    assert_eq!(count.percent(), judged.yield_percent);
    assert_eq!(count.interval, wilson_interval(3, 5));
    let failing = statistics
        .failing_trials()
        .map(|trial| (trial.index(), trial.seed(), trial.value))
        .collect::<Vec<_>>();
    assert_eq!(
        failing,
        [
            (Some(1), Some(4_001), Some(39.0)),
            (Some(2), Some(4_002), None)
        ]
    );
    assert!(
        statistics.per_point.is_empty(),
        "the trials ran at one point"
    );
}

/// A row's yield is the count the acceptance gate divides: the gate blocks
/// on it exactly when the row's percentage is under the gate's.
#[test]
fn a_rows_yield_is_the_count_the_gate_divides() {
    let gain = entry("gain", Some(40.0), None, "dB");
    let specifications = vec![governed(&gain, |_| {})];
    let run = history(vec![monte_carlo(
        None,
        11,
        &[(
            "gain",
            &[Some(42.0), Some(39.0), None, Some(45.0), Some(41.0)],
        )],
    )]);
    for (percent, blocked) in [(80.0, true), (50.0, false)] {
        let policy = SpecificationPolicy {
            monte_carlo: MonteCarloSpecificationGate::YieldAtLeast { percent },
            ..SpecificationPolicy::default()
        };
        let sheet = build(&specifications, &policy, &run, None);
        assert_rows_agree(&sheet, &specifications, &policy, &run);

        let count = sheet.rows[0]
            .statistics
            .as_ref()
            .and_then(|statistics| statistics.yield_count)
            .expect("a limited row has a yield");
        assert_eq!((count.passing, count.total), (3, 5));
        assert_eq!(
            sheet.summary.acceptance,
            Some(Acceptance {
                blocked,
                blocking: if blocked { vec![0] } else { Vec::new() },
            }),
            "a {percent} % gate"
        );
    }
}

#[test]
fn joint_yield_counts_the_trials_that_pass_every_requirement() {
    let specifications = vec![
        limit("gain", Some(40.0), None, "dB"),
        limit("pm", Some(45.0), None, "deg"),
    ];
    let policy = SpecificationPolicy::default();
    let trials = monte_carlo(
        None,
        1,
        &[
            ("gain", &[Some(42.0), Some(39.0), Some(44.0), Some(45.0)]),
            ("pm", &[Some(50.0), Some(50.0), Some(44.0), Some(50.0)]),
        ],
    );
    let run = history(vec![trials.clone()]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);
    assert_eq!(
        sheet.joint_yield,
        Some(JointYield::Counted {
            passing: 2,
            total: 4,
            specifications: 2,
            points: 1,
        })
    );

    // A second analysis measured gain alone, so gain was judged over trials
    // pm never saw: no trial can be said to pass both.
    let run = history(vec![
        trials,
        monte_carlo(None, 9, &[("gain", &[Some(43.0)])]),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);
    assert_eq!(sheet.joint_yield, Some(JointYield::DifferentTrials));
}

/// A run's trial solves each analysis apart: a gain read from a trial's AC
/// sweep and an offset from its operating point are one draw, so the joint
/// yield counts the trials that pass both.
#[test]
fn a_trials_analyses_are_one_draw() {
    let specifications = vec![
        limit("gain", Some(40.0), None, "dB"),
        limit("offset", None, Some(2.0), "mV"),
    ];
    let policy = SpecificationPolicy::default();
    let trial = |number| {
        Some(
            at("TT", 1.8, 27.0, false).with_trial(Some(AnalysisResultTrial {
                number,
                seed: 6_699,
            })),
        )
    };
    let mut analyses = Vec::new();
    for (number, gain, offset) in [
        (1, 42.0, 1.0),
        (2, 39.0, 1.0),
        (3, 44.0, 3.0),
        (4, 45.0, 0.5),
    ] {
        analyses.push(measured(
            AnalysisType::DcOp,
            trial(number),
            &[("offset", offset)],
        ));
        analyses.push(measured(AnalysisType::Ac, trial(number), &[("gain", gain)]));
    }
    let run = history(analyses);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);
    assert_eq!(
        sheet.joint_yield,
        Some(JointYield::Counted {
            passing: 2,
            total: 4,
            specifications: 2,
            points: 1,
        })
    );
}

/// An operating point and a transient of one trial that both give the value
/// give it once: the worse of the two, which is what a run of the test
/// without trials is judged by. The spread, the capability and the counts are
/// those of the trials, not of the analyses.
#[test]
fn a_trial_is_one_sample_however_many_analyses_give_its_value() {
    let specification = governed(&entry("peak", None, Some(2.6), "V"), |_| {});
    let specifications = vec![specification];
    let policy = SpecificationPolicy::default();
    let trial = |number| {
        Some(at("TT", 1.8, 27.0, false).with_trial(Some(AnalysisResultTrial { number, seed: 5 })))
    };
    // The transient is the worse in the first two, the operating point in
    // the others.
    let peaks = [(2.50, 2.52), (2.55, 2.63), (2.48, 2.47), (2.54, 2.50)];
    let mut analyses = Vec::new();
    for (number, (operating_point, transient)) in (1..).zip(peaks) {
        for (kind, peak) in [
            (AnalysisType::DcOp, operating_point),
            (AnalysisType::Transient, transient),
        ] {
            analyses.push(measured(kind, trial(number), &[("peak", peak)]));
        }
    }
    let judged = judge_monte_carlo_trials(&analyses.iter().collect::<Vec<_>>(), &specifications);
    let run = history(analyses);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let row = &sheet.rows[0];
    let statistics = row.statistics.as_ref().expect("the row has trials");
    let samples = [2.52, 2.63, 2.48, 2.54];
    assert_eq!(statistics.samples(), samples);
    assert_eq!(statistics.draws, 4);
    let count = statistics.yield_count.expect("a limited row has a yield");
    assert_eq!((count.passing, count.total), (3, 4));
    let mean = samples.iter().sum::<f64>() / 4.0;
    let squares = samples.map(|sample| (sample - mean).powi(2));
    let sigma = (squares.iter().sum::<f64>() / 3.0).sqrt();
    let spread = &statistics.distribution;
    assert!((spread.std_dev - sigma).abs() < 1e-12, "{}", spread.std_dev);
    let capability = (2.6 - mean) / (3.0 * sigma);
    let stated = spread.cpk.expect("a limited row has a capability");
    assert!((stated - capability).abs() < 1e-12, "{stated}");
    // The analysis whose value it is: trial 2's transient, trial 3's
    // operating point.
    assert_eq!(statistics.trials[1].analysis, 3);
    assert_eq!(statistics.trials[2].analysis, 4);
    let verdict = row.verdict.as_ref().expect("a judged row");
    assert_eq!(
        (verdict.passing_evidence_count(), verdict.evidence_count()),
        (3, 4)
    );

    assert_eq!(judged[0].samples, samples);
    assert_eq!((judged[0].pass_count, judged[0].total_runs), (3, 4));
}

/// The trials of a run without corners were drawn at its nominal point: the
/// run solved one point, not two. The nominal value stays that of the
/// nominal solve, and the worst is the worst trial's.
#[test]
fn trials_drawn_at_the_nominal_conditions_are_at_the_nominal_point() {
    let specifications = vec![limit("peak", None, Some(2.6), "V")];
    let policy = SpecificationPolicy::default();
    let nominal = |celsius| at("", 1.8, celsius, celsius == 27.0);
    let trial = |celsius, number| {
        at("", 1.8, celsius, false).with_trial(Some(AnalysisResultTrial { number, seed: 5 }))
    };
    let solve = |point, peak| measured(AnalysisType::DcOp, Some(point), &[("peak", peak)]);
    let mut analyses = vec![
        solve(nominal(27.0), 2.1),
        solve(trial(27.0, 1), 2.45),
        solve(trial(27.0, 2), 2.65),
    ];
    let sheet = build(&specifications, &policy, &history(analyses.clone()), None);
    assert_eq!(sheet.points.len(), 1);
    assert!(sheet.points[0].nominal);
    let row = &sheet.rows[0];
    let nominal_cell = row.nominal.as_ref().expect("a nominal point");
    assert_eq!(nominal_cell.value, Some(2.1));
    assert_eq!(nominal_cell.status, CellStatus::Pass);
    assert_eq!(nominal_cell.evidence.map(|read| read.analysis), Some(0));
    assert_eq!(row.cells[0].value, Some(2.65));
    assert_eq!(row.cells[0].evidence_count, 3);
    let statistics = row.statistics.as_ref().expect("trials");
    assert_eq!(statistics.samples(), [2.45, 2.65]);

    // A corner beside it stays a point of its own, trials and all.
    analyses.push(solve(trial(85.0, 1), 2.55));
    let sheet = build(&specifications, &policy, &history(analyses), None);
    assert_eq!(sheet.points.len(), 2);
    assert_eq!(sheet.rows[0].cells[1].value, Some(2.55));
}

/// Trials that ran at two points are counted together for the row and
/// apart for each point.
#[test]
fn monte_carlo_at_two_points_gives_statistics_per_point() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        monte_carlo(
            Some(at("SS", 1.62, 125.0, false)),
            100,
            &[("gain", &[Some(38.0), Some(41.0)])],
        ),
        monte_carlo(
            Some(at("TT", 1.8, 27.0, true)),
            200,
            &[("gain", &[Some(44.0), Some(43.0), Some(39.0)])],
        ),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let row = &sheet.rows[0];
    let statistics = row.statistics.as_ref().expect("the row has trials");
    let count = statistics.yield_count.expect("a limited row has a yield");
    assert_eq!((count.passing, count.total), (3, 5));
    let per_point = statistics
        .per_point
        .iter()
        .map(|point| {
            let count = point.yield_count.expect("a limited row has a yield");
            (
                point.point,
                point.trials,
                count.passing,
                point.distribution.count,
            )
        })
        .collect::<Vec<_>>();
    // The nominal point heads the sheet, so its trials come first.
    assert_eq!(per_point, [(Some(0), 3, 2, 3), (Some(1), 2, 1, 2)]);
    assert_eq!(row.cells[0].evidence_count, 3);
    assert_eq!(row.cells[1].evidence_count, 2);
    assert_eq!(row.cells[1].value, Some(38.0));
}

/// A plan's Monte Carlo run at two corners: the trials it drew at each
/// corner are that corner's point, even where both corners solve at the same
/// conditions, and each point is named by its corner alone.
#[test]
fn monte_carlo_trials_at_each_corner_are_that_corner() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let trial = |corner: &str, number: u64, gain: f64| {
        let point = at("TT", 1.8, 27.0, false)
            .with_corner(Some(crate::provenance::trial_point_name(corner, number)))
            .expect("a named point")
            .with_trial(Some(crate::provenance::AnalysisResultTrial {
                number,
                seed: 5,
            }));
        measured(AnalysisType::Ac, Some(point), &[("gain", gain)])
    };
    let run = history(vec![
        trial("typical", 1, 41.0),
        trial("hot", 1, 39.0),
        trial("typical", 2, 42.0),
        trial("hot", 2, 41.5),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let statistics = sheet.rows[0]
        .statistics
        .as_ref()
        .expect("the row has trials");
    let per_point = statistics
        .per_point
        .iter()
        .map(|point| {
            let at = &sheet.points[point.point.expect("a point")];
            let count = point.yield_count.expect("a limited row has a yield");
            (at.corner.as_deref(), point.trials, count.passing)
        })
        .collect::<Vec<_>>();
    assert_eq!(per_point, [(Some("typical"), 2, 2), (Some("hot"), 2, 1)]);
}

/// Trial `number` of a plan's Monte Carlo run, seed 5, at the corner
/// `corner`, measuring each `(name, value)`.
fn corner_trial(corner: &str, number: u64, values: &[(&str, f64)]) -> AnalysisResult {
    let point = at("TT", 1.8, 27.0, false)
        .with_corner(Some(crate::provenance::trial_point_name(corner, number)))
        .expect("a named point")
        .with_trial(Some(AnalysisResultTrial { number, seed: 5 }));
    measured(AnalysisType::Ac, Some(point), values)
}

/// Forty trials at three corners, gain failing eight of them at fast_hot
/// alone: each trial is one die at three conditions, failing where it fails
/// at any. The specification yields 32 of 40 trials, not 112 of 120, its
/// interval counts 40, the joint yield is the same, and a 90 % gate blocks
/// the run. Each corner keeps its own yield.
#[test]
fn a_trial_at_several_corners_is_one_trial_failing_where_any_corner_fails() {
    let gain = entry("gain", Some(40.0), None, "dB");
    let specifications = vec![governed(&gain, |_| {})];
    let policy = SpecificationPolicy {
        monte_carlo: MonteCarloSpecificationGate::YieldAtLeast { percent: 90.0 },
        ..SpecificationPolicy::default()
    };
    let mut analyses = Vec::new();
    for corner in ["typical", "slow_cold", "fast_hot"] {
        for number in 1..=40 {
            let fails = corner == "fast_hot" && number % 5 == 0;
            let gain = if fails { 39.5 } else { 42.0 };
            analyses.push(corner_trial(corner, number, &[("gain", gain)]));
        }
    }
    let run = history(analyses);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let statistics = sheet.rows[0]
        .statistics
        .as_ref()
        .expect("the row has trials");
    assert_eq!(statistics.trials.len(), 120, "each corner's trial is kept");
    assert_eq!(statistics.draws, 40);
    let count = statistics.yield_count.expect("a limited row has a yield");
    assert_eq!((count.passing, count.total), (32, 40));
    assert_eq!(count.interval, wilson_interval(32, 40), "n is the trials");
    assert_eq!(
        sheet.joint_yield,
        Some(JointYield::Counted {
            passing: 32,
            total: 40,
            specifications: 1,
            points: 3,
        })
    );
    assert_eq!(
        sheet.summary.acceptance,
        Some(Acceptance {
            blocked: true,
            blocking: vec![0],
        }),
        "80 % of the trials hold, under the 90 % gate"
    );
    let per_point = statistics
        .per_point
        .iter()
        .map(|point| {
            let at = &sheet.points[point.point.expect("a point")];
            let count = point.yield_count.expect("a limited row has a yield");
            (at.corner.as_deref(), count.passing, count.total)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        per_point,
        [
            (Some("typical"), 40, 40),
            (Some("slow_cold"), 40, 40),
            (Some("fast_hot"), 32, 40)
        ]
    );
}

/// A trial that fails gain at one corner and phase margin at the other is
/// one failing trial in the joint yield, not two; each specification counts
/// it failing once.
#[test]
fn a_trial_failing_two_specifications_at_two_corners_fails_once() {
    let specifications = vec![
        limit("gain", Some(40.0), None, "dB"),
        limit("pm", Some(45.0), None, "deg"),
    ];
    let policy = SpecificationPolicy::default();
    let mut analyses = Vec::new();
    for corner in ["cold", "hot"] {
        for number in 1..=4 {
            let gain = if corner == "cold" && number == 2 {
                39.0
            } else {
                42.0
            };
            let pm = if corner == "hot" && number == 2 {
                44.0
            } else {
                50.0
            };
            analyses.push(corner_trial(corner, number, &[("gain", gain), ("pm", pm)]));
        }
    }
    let run = history(analyses);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    for row in &sheet.rows {
        let count = row
            .statistics
            .as_ref()
            .and_then(|statistics| statistics.yield_count)
            .expect("a limited row has a yield");
        assert_eq!((count.passing, count.total), (3, 4), "{}", row.name);
    }
    assert_eq!(
        sheet.joint_yield,
        Some(JointYield::Counted {
            passing: 3,
            total: 4,
            specifications: 2,
            points: 2,
        })
    );
}

/// Where one trial ran at a corner another did not, as a run stopped between
/// corners leaves them, no trial can be said to pass across them all.
#[test]
fn trials_that_ran_at_different_corners_have_no_joint_yield() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        corner_trial("cold", 1, &[("gain", 42.0)]),
        corner_trial("cold", 2, &[("gain", 42.0)]),
        corner_trial("hot", 1, &[("gain", 39.0)]),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let count = sheet.rows[0]
        .statistics
        .as_ref()
        .and_then(|statistics| statistics.yield_count)
        .expect("a limited row has a yield");
    assert_eq!(
        (count.passing, count.total),
        (1, 2),
        "each trial where it ran"
    );
    assert_eq!(sheet.joint_yield, Some(JointYield::DifferentTrials));
}

/// A run whose trials ran at one point counts as it always has: every
/// trial, the ones that hold, and the interval on them, to the bit.
#[test]
fn trials_at_one_point_count_as_they_always_have() {
    let specifications = vec![
        limit("gain", Some(40.0), None, "dB"),
        limit("pm", Some(45.0), None, "deg"),
    ];
    let policy = SpecificationPolicy::default();
    let gains = [
        Some(42.0),
        Some(39.0),
        None,
        Some(45.0),
        Some(41.0),
        Some(40.5),
    ];
    let pms = [
        Some(50.0),
        Some(50.0),
        Some(50.0),
        Some(44.0),
        Some(50.0),
        Some(46.0),
    ];
    let run = history(vec![monte_carlo(
        None,
        77,
        &[("gain", &gains), ("pm", &pms)],
    )]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    for (row, values, floor) in [(0, &gains, 40.0), (1, &pms, 45.0)] {
        let statistics = sheet.rows[row]
            .statistics
            .as_ref()
            .expect("the row has trials");
        let passing = values
            .iter()
            .filter(|value| value.is_some_and(|value| value >= floor))
            .count();
        assert_eq!(statistics.draws, values.len());
        let count = statistics.yield_count.expect("a limited row has a yield");
        assert_eq!((count.passing, count.total), (passing, values.len()));
        let (low, high) = count.interval.expect("an interval");
        let (pooled_low, pooled_high) =
            wilson_interval(passing, values.len()).expect("an interval");
        assert_eq!(
            (low.to_bits(), high.to_bits()),
            (pooled_low.to_bits(), pooled_high.to_bits())
        );
    }
    assert_eq!(
        sheet.joint_yield,
        Some(JointYield::Counted {
            passing: 3,
            total: 6,
            specifications: 2,
            points: 1,
        })
    );
}
