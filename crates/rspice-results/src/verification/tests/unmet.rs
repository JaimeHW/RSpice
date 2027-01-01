//! What is said of the specifications a run does not meet.

use super::*;
use crate::run::SimulationRunLifecycle;
use crate::specification::MonteCarloSpecificationGate;
use crate::verification::{shortfalls, told_lines};

/// What is said of a run of `analyses` once it has ended, judged by `limits`
/// under `policy`.
fn said(
    limits: &[PreparedSpecification],
    policy: &SpecificationPolicy,
    analyses: Vec<AnalysisResult>,
) -> Vec<String> {
    let mut run = sealed(SimulationPlanId::new(), limits, policy, analyses);
    run.lifecycle = SimulationRunLifecycle::Running;
    run.finish_lifecycle(SimulationRunLifecycle::Completed, || {
        Ok(std::time::Duration::from_secs(1))
    })
    .expect("the run ends");
    let told = shortfalls(&run);
    assert_eq!(
        told.len(),
        run.unmet_specifications()
            .map_or(0, |count| count.failing + count.undecided),
        "each specification that keeps the run from being accepted is told of"
    );
    told.into_iter().map(|told| told.sentence).collect()
}

fn ungated() -> SpecificationPolicy {
    SpecificationPolicy::default()
}

fn op(point: Option<AnalysisResultPvtPoint>, values: &[(&str, f64)]) -> AnalysisResult {
    measured(AnalysisType::DcOp, point, values)
}

#[test]
fn a_failed_specification_says_its_value_and_what_it_must_be() {
    let limits = [
        limit("vlow", None, Some(2.4), "V"),
        limit("gain", Some(40.0), None, "dB"),
        limit("bw", Some(10.0e6), Some(20.0e6), "Hz"),
        limit("idd", None, Some(1.2e-3), "A"),
    ];
    let run = op(
        None,
        &[
            ("vlow", 2.5),
            ("gain", 42.0),
            ("bw", 25.0e6),
            ("idd", 1.5e-3),
        ],
    );
    assert_eq!(
        said(&limits, &ungated(), vec![run]),
        [
            "vlow is 2.5 V. It must be at most 2.4 V.",
            "bw is 25 MHz. It must be between 10 MHz and 20 MHz.",
            "idd is 1.5 mA. It must be at most 1.2 mA.",
        ]
    );

    let guarded = |name: &str, edit: &dyn Fn(&mut SpecificationDefinition)| {
        governed(&entry(name, None, Some(2.4), "V"), |definition| {
            edit(definition);
        })
    };
    let toleranced = [
        guarded("vlow", &|definition| {
            definition.comparison = SpecificationComparison::EqualWithin {
                target: 2.4,
                tolerance: 0.05,
            };
        }),
        guarded("vhold", &|definition| definition.guard_band = Some(0.2)),
    ];
    assert_eq!(
        said(
            &toleranced,
            &ungated(),
            vec![op(None, &[("vlow", 2.5), ("vhold", 2.5)])]
        ),
        [
            "vlow is 2.5 V. It must be 2.4 V \u{b1} 50 mV.",
            "vhold is 2.5 V. It must be at most 2.4 V, with a guard band of 200 mV.",
        ]
    );

    // A value that rounds to its limit is given the digits that tell the two
    // apart.
    assert_eq!(
        said(
            &limits[..1],
            &ungated(),
            vec![op(None, &[("vlow", 2.400_04)])]
        ),
        ["vlow is 2.40004 V. It must be at most 2.4 V."]
    );
}

#[test]
fn a_specification_that_fails_at_points_says_where() {
    let limits = [limit("vlow", None, Some(2.4), "V")];
    let corner = |name: &str, celsius: f64, nominal: bool| {
        at("TT", 1.8, celsius, nominal)
            .with_corner(Some(name.to_owned()))
            .expect("a corner's name")
    };
    let run = |heavy: f64, light: f64| {
        vec![
            op(Some(corner("nominal", 27.0, true)), &[("vlow", 2.3)]),
            op(Some(corner("heavy", 125.0, false)), &[("vlow", heavy)]),
            op(Some(corner("light", -40.0, false)), &[("vlow", light)]),
        ]
    };
    assert_eq!(
        said(&limits, &ungated(), run(2.5, 2.2)),
        ["vlow is 2.5 V at heavy. It must be at most 2.4 V."]
    );
    assert_eq!(
        said(&limits, &ungated(), run(2.5, 2.45)),
        ["vlow is up to 2.5 V at 2 of 3 points. It must be at most 2.4 V."]
    );

    let mut trials = vec![Some(2.0); 25];
    (trials[3], trials[9], trials[20]) = (Some(1.7), Some(1.6), Some(1.75));
    let floor = [limit("vlow", Some(1.8), None, "V")];
    let drawn = |trials: &[Option<f64>]| vec![monte_carlo(None, 7, &[("vlow", trials)])];
    assert_eq!(
        said(&floor, &ungated(), drawn(&trials)),
        ["vlow is down to 1.6 V in 3 of 25 trials. It must be at least 1.8 V."]
    );
    let gated = SpecificationPolicy {
        monte_carlo: MonteCarloSpecificationGate::YieldAtLeast { percent: 95.0 },
        ..SpecificationPolicy::default()
    };
    let governed = [governed(&entry("vlow", Some(1.8), None, "V"), |_| {})];
    assert_eq!(
        said(&governed, &gated, drawn(&trials)),
        [
            "vlow is down to 1.6 V in 3 of 25 trials. It must be at least 1.8 V in at least \
             95 % of the trials."
        ]
    );
}

#[test]
fn a_specification_with_no_value_says_why() {
    let limits = [
        limit("pm", Some(45.0), None, "deg"),
        limit("gain", Some(40.0), None, "dB"),
    ];
    let mut failed = op(None, &[]);
    failed.success = false;
    failed.error_message = Some("The operating point did not converge.".to_owned());
    assert_eq!(
        said(&limits[..1], &ungated(), vec![failed]),
        ["pm has no value: The operating point did not converge."]
    );
    assert_eq!(
        said(&limits, &ungated(), vec![op(None, &[("gain", 41.0)])]),
        ["pm was not measured: nothing in the run answered it."]
    );
    let trials = [Some(41.0), None, Some(42.0)];
    assert_eq!(
        said(
            &limits[1..],
            &ungated(),
            vec![monte_carlo(None, 7, &[("gain", &trials)])]
        ),
        ["gain has no value in trial 2: the simulation or the measurement failed."]
    );
}

/// A run that was cut short leaves a specification undecided, which is not a
/// failure: the run and the sheet count it apart from those that fail, and
/// it still keeps the run from being accepted as the policy has it. The row
/// gives the reason as a sentence, and what is said of the run has it inside
/// one.
#[test]
fn a_specification_of_a_cut_short_run_says_why_it_is_not_decided() {
    let limits = [limit("gain", Some(40.0), None, "dB")];
    let cut_short = || {
        let mut analysis = op(None, &[("gain", 41.0)]);
        analysis.checks.cut_short = Some(crate::cut_short::CutShort {
            last_time: 3.0e-3,
            stop_time: 10.0e-3,
            measurements: vec!["gain".to_owned()],
            assertions: Vec::new(),
        });
        analysis
    };
    assert_eq!(
        said(&limits, &ungated(), vec![cut_short()]),
        [
            "gain is not decided: the transient stopped at 3 ms of 10 ms, because its results \
             had no more room."
        ]
    );
    let plan = SimulationPlanId::new();
    let ended = |limits: &[PreparedSpecification]| {
        let mut run = sealed(plan, limits, &ungated(), vec![cut_short()]);
        run.lifecycle = SimulationRunLifecycle::Running;
        run.finish_lifecycle(SimulationRunLifecycle::Completed, || {
            Ok(std::time::Duration::from_secs(1))
        })
        .expect("the run ends");
        run
    };
    let run = ended(&limits);
    let sheet = build(&limits, &ungated(), &run, Some(plan));
    assert_eq!(
        sheet.rows[0].failure.as_deref(),
        Some("The transient stopped at 3 ms of 10 ms, because its results had no more room.")
    );
    assert_eq!(sheet.rows[0].status, Some(RowStatus::NotDecided));
    assert_eq!(sheet.unmeasured_words().as_deref(), Some("1 not decided"));
    assert!(
        sheet
            .summary
            .acceptance
            .is_some_and(|acceptance| acceptance.blocked)
    );
    let unmet = run.unmet_specifications().expect("it is not accepted");
    assert!(!unmet.fails());
    assert_eq!(unmet.words(), "1 specification not decided");

    // Beside one that fails, the run is said to fail that one alone.
    let limits = [
        limit("gain", Some(40.0), None, "dB"),
        limit("bandwidth", Some(1.0e6), None, "Hz"),
    ];
    let unmet = ended(&limits)
        .unmet_specifications()
        .expect("two are not met");
    assert_eq!((unmet.failing, unmet.undecided), (1, 1));
    assert_eq!(unmet.words(), "1 of 2 specifications fails");
}

#[test]
fn only_the_first_three_are_told_of_and_the_rest_are_counted() {
    let lines = |count: usize| told_lines((1..=count).map(|at| format!("{at}")).collect());
    assert_eq!(lines(3), ["1", "2", "3"]);
    assert_eq!(lines(7), ["1", "2", "3", "and 4 more"]);
}
