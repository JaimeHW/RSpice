//! What the plot of a waveform over its reference holds: axes that are never
//! empty, decades where the runs were swept over them, and the place the two
//! differ most.

use super::*;
use crate::state::{
    RegressionComparisonMethod, RegressionTargetKind, RegressionTargetSelector, RetainedTrace,
};

fn held(x: Vec<f64>, y: Vec<f64>) -> HeldWaveform {
    held_waveform(&RetainedTrace::new("V(out)", x, y, "#fff")).expect("samples in memory")
}

fn picture(reference: HeldWaveform, current: HeldWaveform) -> Picture {
    Picture::of(reference, current, None, "V").expect("a picture")
}

fn tolerance(absolute: f64, relative: f64) -> RegressionToleranceRule {
    RegressionToleranceRule {
        target: RegressionTargetSelector {
            source_domain: crate::state::AnalysisResultSourceDomain::SimulationPlan,
            source_instance_id: crate::product::AnalysisInstanceId::new(),
            kind: RegressionTargetKind::Waveform,
            name: "v(out)".to_owned(),
            occurrence: 0,
        },
        method: RegressionComparisonMethod::AbsoluteRelativeEnvelope,
        absolute_tolerance: absolute,
        relative_tolerance: relative,
        time_skew_allowance: 0.0,
        comparison_window: None,
    }
}

/// A supply rail, a node that stays at zero, and a rail that moves by the
/// last bit stand in the middle of an axis with a scale, never on one of no
/// height.
#[test]
fn a_level_stands_in_the_middle_of_its_axis() {
    let time = || vec![0.0, 1.0e-6, 2.0e-6];
    let level = |value: f64| held(time(), vec![value; 3]);
    for (value, range) in [
        (1.8, (1.62, 1.98)),
        (0.0, (-1.0, 1.0)),
        (-5.0, (-5.5, -4.5)),
    ] {
        let drawn = picture(level(value), level(value));
        assert!(
            (drawn.y.0 - range.0).abs() < 1.0e-12,
            "{value}: {:?}",
            drawn.y
        );
        assert!(
            (drawn.y.1 - range.1).abs() < 1.0e-12,
            "{value}: {:?}",
            drawn.y
        );
        assert_eq!(drawn.largest, None, "the two are the same");
    }
    let last_bit = held(time(), vec![1.8, 1.8 + f64::EPSILON, 1.8]);
    let drawn = picture(level(1.8), last_bit);
    assert!(drawn.y.1 - drawn.y.0 > 0.3, "{:?}", drawn.y);
}

#[test]
fn a_single_point_has_an_axis_either_side() {
    let drawn = picture(held(vec![2.0], vec![1.0]), held(vec![2.0], vec![1.5]));
    assert!(drawn.x.0 < 2.0 && drawn.x.1 > 2.0, "{:?}", drawn.x);
    assert!(drawn.y.0 < 1.0 && drawn.y.1 > 1.5, "{:?}", drawn.y);
    let (difference, row) = drawn.largest.expect("the two differ");
    assert_eq!((row.x, row.difference(), difference), (2.0, 0.5, 0.5));
}

/// Two decade sweeps are drawn over decades, and a transient beside either
/// is not.
#[test]
fn a_decade_sweep_is_drawn_over_decades() {
    let sweep = |points: i32| {
        let x = (0..=9 * points)
            .map(|point| 10f64.powf(f64::from(point) / f64::from(points)))
            .collect::<Vec<_>>();
        let y = x.iter().map(|x| 1.0 / (1.0 + x / 1.0e6)).collect();
        held(x, y)
    };
    let drawn = picture(sweep(10), sweep(20));
    assert_eq!(drawn.x_scale, XScale::Log10);
    assert!((drawn.x.1 - 1.0e9).abs() < 1.0);
    let line = held(vec![0.0, 1.0, 2.0], vec![0.0; 3]);
    assert_eq!(picture(line, sweep(10)).x_scale, XScale::Linear);
}

/// The readout under the pointer states both runs, what the tolerance allows
/// there and the difference, between the samples too.
#[test]
fn a_reading_states_both_runs_and_their_difference() {
    let rule = tolerance(0.0, 0.1);
    let drawn = Picture::of(
        held(vec![0.0, 2.0e-6], vec![1.0, 3.0]),
        held(vec![0.0, 1.0e-6, 2.0e-6], vec![1.0, 2.5, 3.0]),
        Some(&rule),
        "V",
    )
    .expect("a picture");
    let rows = drawn.readings(1.0e-6, ("s", "V"), Some(&rule));
    let rows = rows
        .iter()
        .map(|(label, value)| (label.as_str(), value.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("Time", "1 \u{00b5}s"),
            ("Current", "2.5 V"),
            ("Reference", "2 V"),
            ("Difference", "+500 mV"),
            ("Allowed", "200 mV"),
        ]
    );
    // Past the end of both there is nothing to state but the place.
    assert_eq!(drawn.readings(5.0e-6, ("s", "V"), Some(&rule)).len(), 1);
}
