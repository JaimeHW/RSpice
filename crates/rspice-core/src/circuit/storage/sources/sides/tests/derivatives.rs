use super::*;

#[test]
fn causal_event_orders_affine_source_curvature_does_not_erase_value_or_slope_jumps() {
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for waveform in [
            SourceSpec::Dc(2.0),
            pulse([1.0, 0.25, 0.25, 1.0, 4.0], 0.0),
            SourceSpec::Pat {
                vhi: 1.0,
                vlo: 0.0,
                delay: 0.0,
                rise: 0.25,
                fall: 0.25,
                sample: 1.0,
                data: "B10".into(),
                repeat_count: -1,
            },
            SourceSpec::DcTransient {
                dc_value: 17.0,
                transient: Box::new(SourceSpec::Pwl {
                    points: vec![(0.0, 0.0), (1.0, 1.0), (1.0, 2.0), (2.0, 0.0)],
                    delay: 0.0,
                    repeat_from: None,
                }),
            },
        ] {
            let pair = sources(waveform, dialect);
            for time in [0.0, 1.0, 1.125, 1.25, 2.0] {
                for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
                    assert_eq!(
                        pair.0.time_derivative_at_on_side(0, time, 2, side),
                        Some(0.0)
                    );
                    assert_eq!(
                        pair.1.time_derivative_at_on_side(0, time, 2, side),
                        Some(0.0)
                    );
                }
            }
            if matches!(pair.0.source_specs[0], Some(SourceSpec::DcTransient { .. })) {
                check(&pair, 1.0, [1.0, 2.0]);
                check_slopes(&pair, 1.0, [1.0, -2.0]);
            }
        }
        let tone = sources(
            SourceSpec::Sin {
                offset: 0.0,
                amplitude: 1.0,
                frequency: 1.0,
                delay: 1.0,
                damping: 0.0,
                phase: 0.7,
                cycles: None,
                timing_rule: crate::netlist::SinTimingRule::Dialect,
            },
            dialect,
        );
        // Regular curvature is finite on both sides even though the first
        // derivative jumps. Keep that jump visible as a separate event.
        check_slopes(&tone, 1.0, [0.0, std::f64::consts::TAU * 0.7_f64.cos()]);
        for (side, expected) in [
            (SourceTimeSide::LeftLimit, 0.0),
            (
                SourceTimeSide::RightLimit,
                -std::f64::consts::TAU.powi(2) * 0.7_f64.sin(),
            ),
        ] {
            for actual in [
                tone.0.time_derivative_at_on_side(0, 1.0, 2, side),
                tone.1.time_derivative_at_on_side(0, 1.0, 2, side),
            ] {
                assert!((actual.unwrap() - expected).abs() <= 2e-14 * expected.abs());
            }
        }
    }
}

fn check_slopes(pair: &(VoltageSources, CurrentSources), time: Value, expected: [Value; 2]) {
    for (side, expected) in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit]
        .into_iter()
        .zip(expected)
    {
        for actual in [
            pair.0.time_derivative_at_on_side(0, time, 1, side),
            pair.1.time_derivative_at_on_side(0, time, 1, side),
        ] {
            let actual = actual.expect("finite regular one-sided slope");
            assert!(
                (actual - expected).abs() <= 2e-14 * expected.abs(),
                "{time:e} {side:?}: {actual:e} != {expected:e}"
            );
        }
        assert_eq!(
            pair.0.time_derivative_at_on_side(0, time, 0, side),
            Some(pair.0.transient_value_at_on_side(0, time, side))
        );
        assert_eq!(
            pair.1.time_derivative_at_on_side(0, time, 0, side),
            Some(pair.1.value_at_time_on_side(0, time, side))
        );
    }
}

#[test]
fn advanced_pulse_preserves_a_finite_cycle_after_the_elapsed_time_overflows() {
    let unit = 2.0_f64.powi(1023);
    let pair = sources(
        pulse([-0.5 * unit, unit / 8., unit / 8., 0.375 * unit, unit], 0.),
        SpiceDialect::BestAvailable,
    );
    for cycle in [0.5, 1.5] {
        let start = cycle * unit;
        check_slopes(&pair, start, [0., 8. / unit]);
        check_slopes(&pair, start + unit / 8., [8. / unit, 0.]);
        let midpoint = start + unit / 16.;
        assert_eq!(pair.0.transient_value_at(0, midpoint), 0.5);
        check(&pair, midpoint, [0.5; 2]);
    }
}

#[test]
fn short_period_pulse_publishes_on_the_scheduled_reset_clock() {
    // 3e-9 is one tick earlier than the third reset at 3 * 1e-9.
    // Dividing by the period can nevertheless round its phase to zero.
    let period = 1e-9;
    for delay in [0., period / 3., -0.5 * period] {
        let pair = sources(
            pulse([delay, 1e-10, 1e-10, 1.1e-9, period], 0.),
            SpiceDialect::BestAvailable,
        );
        for cycle in [1., 3., 5., 6., 30.] {
            let reset = period.mul_add(cycle, delay);
            check(&pair, reset, [1., 0.]);
            check_slopes(&pair, reset, [0., 1e10]);
            assert_eq!(pair.0.transient_value_at(0, reset.next_down()), 1.);
            // Only the first reset retains the incoming value.
            let published = if cycle == 1. { 1. } else { 0. };
            assert_eq!(pair.0.transient_value_at(0, reset), published);
            assert!(pair.0.transient_value_at(0, reset.next_up()).abs() < 1e-12);
        }
    }
}

#[test]
fn advanced_pulse_fall_resolves_a_ramp_shorter_than_the_delay_ulp() {
    let tick = 2.0_f64.powi(-42);
    let fall = 2.0_f64.powi(-50);
    for (delay, period, dialect) in [
        (-1024.0, 2048.0, SpiceDialect::BestAvailable),
        (-3072.0, 2048.0, SpiceDialect::Ngspice),
        (-1024.0, 0.0, SpiceDialect::Xyce),
    ] {
        for start in [0.0, tick] {
            let pair = sources(
                pulse([delay, 0.5, fall, 1023.5 + start, period], 0.0),
                dialect,
            );
            for fraction in [0.0, 0.25, 0.5, 0.75, 1.0] {
                let time = start + fraction * fall;
                check(&pair, time, [1.0 - fraction; 2]);
                assert_eq!(pair.0.transient_value_at(0, time), 1.0 - fraction);
            }
            check_slopes(&pair, start, [0.0, -1.0 / fall]);
            check_slopes(&pair, start + fall, [-1.0 / fall, 0.0]);
        }
    }
    // If the next cycle resets the pulse at the start of the fall,
    // the first published endpoint still belongs to the old cycle.
    let reset = sources(
        pulse([-1024.0, 0.5, fall, 1023.5, 1024.0], 0.0),
        SpiceDialect::BestAvailable,
    );
    check(&reset, 0.0, [1.0, 0.0]);
    assert_eq!(reset.0.transient_value_at(0, 0.0), 1.0);
}

#[test]
fn pulse_ramps_use_the_plateau_clock_and_preserve_finite_slopes() {
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        for width in [0.1, 0.2] {
            let pair = sources(pulse([0., 1., 3e-16, width, 2.], 0.), dialect);
            let plateau = 1.0 + width;
            check(&pair, plateau, [1.0; 2]);
            assert_eq!(pair.0.transient_value_at(0, plateau), 1.0);
        }

        let level = 2.0_f64.powi(1023);
        let mut spec = pulse([0., 4., 4., 2., 10.], 0.);
        let SourceSpec::Pulse { v1, v2, .. } = &mut spec else {
            unreachable!()
        };
        *v1 = -level;
        *v2 = level;
        let pair = sources(spec, dialect);
        for (time, value, slope) in [
            (1., -0.5 * level, 0.5 * level),
            (2., 0., 0.5 * level),
            (7., 0.5 * level, -0.5 * level),
            (8., 0., -0.5 * level),
        ] {
            check(&pair, time, [value; 2]);
            check_slopes(&pair, time, [slope; 2]);
            assert_eq!(pair.0.transient_value_at(0, time), value);
            assert_eq!(pair.0.time_derivative_at(0, time, 1), Some(slope));
        }
    }
}

#[test]
fn delayed_pulse_falls_preserve_the_period_boundary_and_its_neighbors() {
    let period = 1e-8;
    let rate = 1. / 1e-9;
    // Adding the span to the rounded cycle start lands a tick late at
    // 2 us and a tick early at 5 us. Nearby delays must stay in order.
    for (count, offsets) in [
        (200_f64, [-2., -0.125, 0., 0.125]),
        (500., [-0.125, 0., 0.125, 2.]),
    ] {
        let seam = count * period;
        let tick = seam.next_up() - seam;
        for (offset, end) in offsets
            .into_iter()
            .zip([seam.next_down(), seam, seam, seam.next_up()])
        {
            let delay = 2e-9 + offset * tick;
            let timing = [delay, 1e-9, 1e-9, 6e-9, period];
            let base = period.mul_add(count - 1., delay);
            assert_eq!(
                VoltageSources::repeated_pulse_clocks(timing, count - 1., base)[3],
                end
            );
            let pair = sources(pulse(timing, 0.), SpiceDialect::BestAvailable);
            check_slopes(&pair, end.next_down(), [-rate, -rate]);
            check_slopes(&pair, end, [-rate, 0.]);
            check_slopes(&pair, end.next_up(), [0., 0.]);
            check(&pair, end, [0., 0.]);
            assert!(pair.0.transient_value_at(0, end.next_down()) > 0.);
            assert_eq!(pair.0.transient_value_at(0, end), 0.);
            assert_eq!(pair.0.transient_value_at(0, end.next_up()), 0.);
        }
    }
}

#[test]
fn physical_source_slopes_select_both_pulse_corners_without_clock_perturbation() {
    for scale in [2.0_f64.powi(-900), 1.0, 2.0_f64.powi(900)] {
        let pair = sources(
            pulse(
                [
                    0.25 * scale,
                    0.5 * scale,
                    0.25 * scale,
                    0.75 * scale,
                    2.0 * scale,
                ],
                0.0,
            ),
            SpiceDialect::Xyce,
        );
        for (time, slopes) in [
            (0.25, [0.0, 2.0]),
            (0.75, [2.0, 0.0]),
            (1.5, [0.0, -4.0]),
            (1.75, [-4.0, 0.0]),
            (2.25, [0.0, 2.0]),
        ] {
            check_slopes(&pair, time * scale, slopes.map(|value| value / scale));
        }
    }
    let pair = sources(pulse([0.25, 0.5, 0.25, 0.75, 2.0], 1.0), SpiceDialect::Xyce);
    check_slopes(&pair, 2.25, [0.0, 0.0]);
    let pair = sources(pulse([1.0, 0.0, 0.0, 1.0, 4.0], 0.0), SpiceDialect::Xyce);
    check_slopes(&pair, 1.0, [0.0, 0.0]);
    check_slopes(&pair, 2.0, [0.0, 0.0]);
    assert!(
        pair.0.time_derivative_at(0, 1.0, 1).unwrap().is_nan(),
        "the published derivative still exposes its impulse"
    );
}

#[test]
fn pulse_slopes_change_on_projected_clocks_only() {
    let [delay, rise, fall, width, period] = [-0.75, 0.23, 0.07, 0.65, 1.0_f64];
    let pair = sources(
        pulse([delay, rise, fall, width, period], 0.0),
        SpiceDialect::BestAvailable,
    );
    // In the advanced cycle a neighbor can round onto the same phase
    // as the corner even though their physical clocks are distinct.
    for (clock, incoming, outgoing) in [
        (delay + (rise + width), 0.0, -1.0 / fall),
        (delay + (rise + width + fall), -1.0 / fall, 0.0),
        (delay + period, 0.0, 1.0 / rise),
    ] {
        for (time, expected) in [
            (clock.next_down(), [incoming; 2]),
            (clock, [incoming, outgoing]),
            (clock.next_up(), [outgoing; 2]),
        ] {
            check_slopes(&pair, time, expected);
            assert_eq!(pair.0.time_derivative_at(0, time, 1), Some(expected[1]));
        }
    }
    // A positive rise can finish on the same clock as its start.
    let pair = sources(
        pulse([1e12, 1e-8, 0.25, 0.5, 1.0], 0.0),
        SpiceDialect::BestAvailable,
    );
    check_slopes(&pair, 1e12, [0.0; 2]);
    assert_eq!(pair.0.time_derivative_at(0, 1e12, 1), Some(0.0));
}

#[test]
fn physical_source_slopes_preserve_pwl_jumps_and_fractional_repeat_seams() {
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let pair = sources(
            SourceSpec::Pwl {
                points: vec![(0.0, 2.0), (1.0, 4.0), (1.0, 9.0), (2.0, 5.0)],
                delay: 10.0,
                repeat_from: None,
            },
            dialect,
        );
        check_slopes(&pair, 10.0, [0.0, 2.0]);
        check_slopes(&pair, 11.0, [2.0, -4.0]);
        check_slopes(&pair, 12.0, [-4.0, 0.0]);
        let pair = sources(
            SourceSpec::Pwl {
                points: vec![(0.0, 0.0), (1.0, 2.0), (2.0, 1.0)],
                delay: 0.0,
                repeat_from: Some(0.5),
            },
            dialect,
        );
        for time in [2.0, 3.5, 5.0] {
            check_slopes(&pair, time, [-1.0, 2.0]);
        }
        check_slopes(&pair, 2.5, [2.0, -1.0]);
    }
}

#[test]
fn physical_source_slopes_use_scaled_differences_and_exact_large_clocks() {
    let pair = sources(
        SourceSpec::Pwl {
            points: vec![(0.0, -Value::MAX), (Value::MAX, Value::MAX)],
            delay: 0.0,
            repeat_from: None,
        },
        SpiceDialect::Xyce,
    );
    check_slopes(&pair, 0.0, [0.0, 2.0]);
    check_slopes(&pair, Value::MAX, [2.0, 0.0]);
    let origin = 1e12;
    let step = 1e12_f64.next_up() - origin;
    let pair = sources(
        SourceSpec::Pwl {
            points: vec![(0.0, 0.0), (step, 1.0), (step, 3.0), (2.0 * step, 2.0)],
            delay: origin,
            repeat_from: None,
        },
        SpiceDialect::Xyce,
    );
    check_slopes(&pair, origin + step, [1.0 / step, -1.0 / step]);
    // This authored duration rounds to a different absolute clock gap.
    let width = 0.00015;
    assert_ne!((origin + width) - origin, width);
    let pair = sources(
        SourceSpec::Pwl {
            points: vec![(0.0, 0.0), (width, 1.0), (width, 3.0), (3.0 * width, 2.0)],
            delay: origin,
            repeat_from: None,
        },
        SpiceDialect::Xyce,
    );
    check_slopes(&pair, origin + width, [1.0 / width, -1.0 / (2.0 * width)]);
}

#[test]
fn profiled_exp_limits_resolve_early_and_relative_falls() {
    use crate::netlist::ExpTimingRule::{Ltspice, Qspice};
    let make = |timing_rule, td1, td2, tau2| {
        sources(
            SourceSpec::Exp {
                v1: 0.0,
                v2: 1.0,
                td1,
                tau1: 1.0,
                td2,
                tau2,
                timing_rule,
            },
            SpiceDialect::Ngspice,
        )
    };
    let lt = make(Ltspice, 10.0, 2.0, 1.0);
    check_slopes(&lt, 2.0, [0.0, -1.0]);
    let residual = (-8.0_f64).exp();
    check_slopes(&lt, 10.0, [-residual, 1.0 - residual]);
    let omitted = make(Ltspice, 10.0, 2.0, Value::NAN);
    check_slopes(&omitted, 2.0, [0.0, -1.0]);
    let step = 100.0 / 1024.0 / 1000.0;
    check_slopes(&omitted, 10.0, [-residual, 1.0 / step - residual]);
    let q = make(Qspice, -2.0, 2.0, 1.0);
    let rise = (-2.0_f64).exp();
    check_slopes(&q, 0.0, [rise, rise - 1.0]);
    for delay in [Value::NAN, 2.0] {
        let q = make(Qspice, 1.0, delay, Value::NAN);
        check_slopes(&q, 3.0, [rise; 2]);
    }
}

#[test]
fn exp_values_and_slopes_preserve_small_starts_and_close_tails() {
    let scale = 1e18;
    let residue = scale * ((-39.0_f64).exp() - (-40.0_f64).exp());
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Xyce,
        SpiceDialect::Ngspice,
    ] {
        for (td1, td2, time, value, slope) in [
            (0.0, 1.0, 1e-18, 1.0, scale),
            (0.0, 1.0, 40.0, residue, -residue),
            (1.0, 2.0, 41.0, residue, -residue),
            (2.0, 1.0, 41.0, -residue, residue),
            (0.0, 1e-18, 1.0, (-1.0_f64).exp(), -(-1.0_f64).exp()),
        ] {
            let pair = sources(
                SourceSpec::Exp {
                    v1: 0.0,
                    v2: scale,
                    td1,
                    tau1: 1.0,
                    td2,
                    tau2: 1.0,
                    timing_rule: Default::default(),
                },
                dialect,
            );
            for side in [
                SourceTimeSide::Published,
                SourceTimeSide::LeftLimit,
                SourceTimeSide::RightLimit,
            ] {
                let actual = pair.0.transient_value_at_on_side(0, time, side);
                assert!(
                    (actual - value).abs() < 1e-13,
                    "{dialect:?} {time} {side:?}: {actual} vs {value}"
                );
            }
            check_slopes(&pair, time, [slope; 2]);
        }
    }
}

fn check_derivatives(
    pair: &(VoltageSources, CurrentSources),
    time: Value,
    order: usize,
    values: [Value; 2],
) {
    for (side, expected) in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit]
        .into_iter()
        .zip(values)
    {
        for got in [
            pair.0.time_derivative_at_on_side(0, time, order, side),
            pair.1.time_derivative_at_on_side(0, time, order, side),
        ] {
            assert!(
                (got.unwrap() - expected).abs() <= 2e-13 * expected.abs(),
                "{time} {side:?} {order} {got:?} != {expected}"
            );
        }
    }
}

#[test]
fn sine_burst_sides_keep_the_authored_phase_and_selected_envelope() {
    use crate::netlist::SinTimingRule::{Dialect, Ltspice, Qspice};
    use std::f64::consts::TAU;

    for timing_rule in [Dialect, Ltspice, Qspice] {
        let burst = |frequency| {
            sources(
                SourceSpec::Sin {
                    offset: 0.0,
                    amplitude: 1.0,
                    frequency,
                    delay: 10.0,
                    damping: 1.0,
                    phase: 0.0,
                    cycles: Some(1.25),
                    timing_rule,
                },
                SpiceDialect::BestAvailable,
            )
        };
        let pair = burst(1.0);
        let peak = (-1.25_f64).exp();
        let held = if timing_rule == Ltspice { 0.0 } else { peak };
        check(&pair, 11.25, [peak, peak]);
        check_slopes(&pair, 11.25, [-peak, -held]);
        check_derivatives(&pair, 11.25, 2, [(1.0 - TAU * TAU) * peak, held]);
        check_derivatives(&pair, 11.25, 3, [(3.0 * TAU * TAU - 1.0) * peak, -held]);
        if timing_rule != Dialect {
            let signed = burst(-1.0);
            let level = if timing_rule == Ltspice {
                1.25_f64.exp()
            } else {
                1.0
            };
            let decay = if timing_rule == Ltspice { 0.0 } else { 1.0 };
            check(&signed, 10.0, [0.0, level]);
            check_slopes(&signed, 10.0, [0.0, -decay]);
            check_derivatives(&signed, 10.0, 2, [0.0, decay]);
        }
    }
}

#[test]
fn negative_exp_fall_publishes_the_profile_side_at_the_rise() {
    use crate::netlist::ExpTimingRule::{Ltspice, Qspice};
    for td1 in [-0.0, 1.0] {
        for timing_rule in [Ltspice, Qspice] {
            let pair = sources(
                SourceSpec::Exp {
                    v1: 0.0,
                    v2: 1.0,
                    td1,
                    tau1: 1.0,
                    td2: -1.0,
                    tau2: 1.0,
                    timing_rule,
                },
                SpiceDialect::BestAvailable,
            );
            let qspice = timing_rule == Qspice;
            let tail = (if qspice { -1.0 } else { -1.0 - td1 }).exp_m1();
            check(&pair, td1, [0.0, tail]);
            check_slopes(&pair, td1, [0.0, -tail]);
            check_derivatives(&pair, td1, 2, [0.0, tail]);
            assert_eq!(
                pair.0.transient_value_at(0, td1),
                if qspice { tail } else { 0.0 }
            );
        }
    }
}

#[test]
fn physical_exp_preserves_finite_decay_when_the_age_overflows() {
    use crate::netlist::ExpTimingRule::Dialect;
    let right = SourceTimeSide::RightLimit;
    let rise = (-2_f64).exp();
    for (td2, tau2, expected) in [
        (Value::INFINITY, Value::INFINITY, 1. - rise),
        (-5e307, 1.25e308, (-1.2_f64).exp() - rise),
    ] {
        let value = VoltageSources::exp_limit::<false>(
            [0., 1.],
            [-1e308, 1e308, td2, tau2],
            Dialect,
            1e308,
            right,
        );
        assert!((value - expected).abs() < 1e-14);
    }

    // The other edge can be arbitrarily fast at that same instant.
    let tiny = Value::from_bits(1);
    assert_eq!(
        VoltageSources::exp_limit::<true>(
            [0., tiny],
            [-1e308, 1e308, 1e308, tiny],
            Dialect,
            1e308,
            right
        ),
        -1.
    );
}

#[test]
fn qspice_relative_exp_return_can_precede_the_finite_time_range() {
    let make = |v2, tau1| {
        sources(
            SourceSpec::Exp {
                v1: 0.,
                v2,
                td1: -1e308,
                tau1,
                td2: -1e308,
                tau2: 1.25e308,
                timing_rule: crate::netlist::ExpTimingRule::Qspice,
            },
            SpiceDialect::BestAvailable,
        )
    };
    let pair = make(1e308, 1e308);
    for time in [0., 1e308] {
        let x = time / 1e308_f64;
        let rise = (-(x + 1.)).exp();
        let fall = (-(x + 2.) / 1.25).exp();
        assert!((pair.0.transient_value_at(0, time) / 1e308 - (fall - rise)).abs() < 1e-14);
        check_slopes(&pair, time, [rise - fall / 1.25; 2]);
        for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
            let rate = pair.0.time_derivative_at_on_side(0, time, 2, side).unwrap();
            assert!((rate * 1e308 - (fall / 1.25_f64.powi(2) - rise)).abs() < 1e-14);
        }
    }
    // At TD1 the other edge can still have a subnormal time constant.
    let tiny = Value::from_bits(1);
    check_slopes(&make(tiny, tiny), -1e308, [0., 1.]);
}

#[test]
fn physical_exp_keeps_the_small_residual_at_a_slow_return() {
    use crate::netlist::ExpTimingRule::{Dialect, Ltspice, Qspice};

    for rule in [Dialect, Ltspice, Qspice] {
        for time in [81_f64.next_down(), 81., 81_f64.next_up(), 90.] {
            let rise = (-(time - 1.) / 2.).exp();
            let fall = -(-(time - 81.).max(0.) / 1e18).exp_m1();
            let expected = 1. + 1e16 * (rise + fall);
            for side in [
                SourceTimeSide::LeftLimit,
                SourceTimeSide::Published,
                SourceTimeSide::RightLimit,
            ] {
                let level = VoltageSources::exp_limit::<false>(
                    [1e16, 1.],
                    [1., 2., 81., 1e18],
                    rule,
                    time,
                    side,
                );
                assert!((level - expected).abs() < 1e-14);
            }
        }
    }
}

#[test]
fn physical_exp_derivatives_keep_regular_curvature_separate_from_steps() {
    use crate::netlist::ExpTimingRule::{Dialect, Ltspice, Qspice};
    let make = |v2, timing_rule, [td1, tau1, td2, tau2]: [Value; 4]| {
        sources(
            SourceSpec::DcTransient {
                dc_value: 17.0,
                transient: Box::new(SourceSpec::Exp {
                    v1: 0.0,
                    v2,
                    td1,
                    tau1,
                    td2,
                    tau2,
                    timing_rule,
                }),
            },
            SpiceDialect::Xyce,
        )
    };
    let regular = make(1.0, Dialect, [1.0, 0.25, 2.0, 0.5]);
    check_derivatives(&regular, 1.0, 2, [0.0, -16.0]);
    let rise = 64.0 * (-4.0_f64).exp();
    check_derivatives(&regular, 2.0, 3, [rise, rise - 8.0]);
    assert_eq!(regular.0.time_derivative_at(0, 1.0, 2), None);
    check_derivatives(&make(1.0, Dialect, [1.0, 0.0, 2.0, 0.5]), 1.0, 2, [0.0; 2]);
    check_derivatives(
        &make(1.0, Ltspice, [2.0, 1.0, 1.0, 0.5]),
        1.0,
        2,
        [0.0, 4.0],
    );
    let early = -(-1.0_f64).exp();
    check_derivatives(
        &make(1.0, Qspice, [1.0, 1.0, 1.0, 0.5]),
        2.0,
        2,
        [early, early + 4.0],
    );
    check_derivatives(
        &make(1e18, Dialect, [0.0, 1.0, 1e-18, 1.0]),
        1.0,
        2,
        [-early; 2],
    );
    check_derivatives(
        &make(1e-300, Dialect, [0.0, 1e-200, 1.0, 1.0]),
        0.0,
        2,
        [0.0, -1e100],
    );
}

#[test]
fn physical_source_slopes_separate_exp_impulses_from_regular_tails() {
    let pair = sources(
        SourceSpec::Exp {
            v1: 0.0,
            v2: 1.0,
            td1: 1.0,
            tau1: 0.25,
            td2: 2.0,
            tau2: 0.5,
            timing_rule: Default::default(),
        },
        SpiceDialect::Xyce,
    );
    check_slopes(&pair, 1.0, [0.0, 4.0]);
    let rise = 4.0 * (-4.0_f64).exp();
    check_slopes(&pair, 2.0, [rise, rise - 2.0]);
    let pair = sources(
        SourceSpec::Exp {
            v1: 0.0,
            v2: 1.0,
            td1: 1.0,
            tau1: 0.0,
            td2: 2.0,
            tau2: 0.5,
            timing_rule: Default::default(),
        },
        SpiceDialect::Xyce,
    );
    check_slopes(&pair, 1.0, [0.0, 0.0]);
    check_slopes(&pair, 2.0, [0.0, -2.0]);
    let tiny = Value::from_bits(1);
    let pair = sources(
        SourceSpec::Exp {
            v1: 0.0,
            v2: tiny,
            td1: 1.0,
            tau1: tiny,
            td2: 2.0,
            tau2: 1.0,
            timing_rule: Default::default(),
        },
        SpiceDialect::Xyce,
    );
    check_slopes(&pair, 1.0, [0.0, 1.0]);
}

#[test]
fn physical_source_slopes_select_delayed_analytic_carriers_and_wrappers() {
    use std::f64::consts::PI;
    let inner = SourceSpec::Sin {
        offset: 1.0,
        amplitude: 2.0,
        frequency: 0.25,
        delay: 1.0,
        damping: 0.1,
        phase: 0.3,
        cycles: None,
        timing_rule: crate::netlist::SinTimingRule::Dialect,
    };
    let expected = 2.0 * (std::f64::consts::FRAC_PI_2 * 0.3_f64.cos() - 0.1 * 0.3_f64.sin());
    let pair = sources(
        SourceSpec::DcTransient {
            dc_value: 17.0,
            transient: Box::new(inner),
        },
        SpiceDialect::Ngspice,
    );
    check_slopes(&pair, 1.0, [0.0, expected]);
    let fm = |phase_modulation, phase_carrier| SourceSpec::Sffm {
        offset: 1.0,
        amplitude: 1.0,
        carrier_freq: 1.0,
        modulation_index: 1.0,
        signal_freq: 0.5,
        delay: 1.0,
        phase_modulation,
        phase_carrier,
    };
    let pair = sources(fm(0.0, 0.0), SpiceDialect::Ngspice);
    check_slopes(&pair, 1.0, [0.0, 3.0 * PI]);
    assert!(pair.0.time_derivative_at(0, 1.0, 1).unwrap().is_nan());
    assert_eq!(pair.0.time_derivative_at(0, 1.0, 2), None);
    // sin(2πt + sin(πt)) has third derivative -π³ - (3π)³ at the origin.
    check_derivatives(&pair, 1.0, 2, [0.0; 2]);
    check_derivatives(&pair, 1.0, 3, [0.0, -28.0 * PI.powi(3)]);
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
        // These dialects ignore delay and both phases.
        let pair = sources(fm(30.0, 90.0), dialect);
        check_derivatives(&pair, 0.0, 3, [-28.0 * PI.powi(3); 2]);
    }
    let pair = sources(
        SourceSpec::Am {
            offset: 1.0,
            modulation_offset: 2.0,
            modulation_amplitude: 1.0,
            modulating_freq: 0.5,
            carrier_freq: 1.0,
            delay: 1.0,
            phase_modulation: 0.0,
            phase_carrier: 0.0,
        },
        SpiceDialect::Ngspice,
    );
    check_slopes(&pair, 1.0, [0.0, 4.0 * PI]);
    check_derivatives(&pair, 1.0, 2, [0.0, 4.0 * PI.powi(2)]);
    check_derivatives(&pair, 1.0, 3, [0.0, -16.0 * PI.powi(3)]);
}

#[test]
fn physical_source_slopes_do_not_invent_higher_distributional_derivatives() {
    let pair = sources(
        SourceSpec::Pwl {
            points: vec![(0.0, 0.0), (1.0, 1.0)],
            delay: 0.0,
            repeat_from: None,
        },
        SpiceDialect::Ngspice,
    );
    for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
        assert_eq!(
            pair.0.time_derivative_at_on_side(0, 1.0, 2, side),
            Some(0.0)
        );
        assert_eq!(
            pair.1.time_derivative_at_on_side(0, 1.0, 2, side),
            Some(0.0)
        );
    }
    // Finite curvature on the open sides does not erase the slope jump or
    // make the published second derivative an ordinary finite value.
    check_slopes(&pair, 1.0, [1.0, 0.0]);
    assert_eq!(pair.0.time_derivative_at(0, 1.0, 2), None);
    assert_eq!(pair.1.time_derivative_at(0, 1.0, 2), None);
}

#[test]
fn overlapping_pat_ramps_keep_distinct_sides_at_reset() {
    let pair = sources(
        SourceSpec::Pat {
            vhi: 1.0,
            vlo: 0.0,
            delay: -2.0,
            rise: 1.0,
            fall: 4.0,
            sample: 1.0,
            data: "B10".into(),
            repeat_count: -1,
        },
        SpiceDialect::Xyce,
    );
    // The fall from local -1 to 3 is still in progress at the 2 s reset.
    check(&pair, 0.0, [0.25, 0.5]);
    check_slopes(&pair, 0.0, [-0.25, 1.0]);
    check(&pair, 0.5, [1.0, 0.625]);
    check_slopes(&pair, 0.5, [1.0, -0.25]);
    check(&pair, 1.5, [0.375; 2]);
}

#[test]
fn physical_source_slopes_refuse_missing_files_invalid_patterns_and_invalid_times() {
    let specs = [
        SourceSpec::PwlFile {
            path: "not-loaded-for-an-unqualified-slope.csv".into(),
            time_scale: 1.0,
            value_scale: 1.0,
            time_offset: 0.0,
            value_offset: 0.0,
            delay: 0.0,
            repeat_from: Some(0.0),
            wav_channel: None,
            data_rule: Default::default(),
        },
        SourceSpec::Pat {
            vhi: 1.0,
            vlo: 0.0,
            delay: 0.0,
            rise: 0.1,
            fall: 0.1,
            sample: 1.0,
            data: "B1X".into(),
            repeat_count: -1,
        },
    ];
    for spec in specs {
        let mut pair = sources(SourceSpec::Dc(0.0), SpiceDialect::Xyce);
        pair.0.source_specs[0] = Some(spec.clone());
        pair.1.source_specs[0] = Some(spec);
        for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
            assert_eq!(pair.0.time_derivative_at_on_side(0, 1.0, 1, side), None);
            assert_eq!(pair.1.time_derivative_at_on_side(0, 1.0, 1, side), None);
            assert_eq!(pair.0.time_derivative_at_on_side(0, 1.0, 2, side), None);
            assert_eq!(pair.1.time_derivative_at_on_side(0, 1.0, 2, side), None);
        }
    }
    let pair = sources(SourceSpec::Dc(1.0), SpiceDialect::Xyce);
    for time in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
        for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
            assert_eq!(pair.0.time_derivative_at_on_side(0, time, 1, side), None);
            assert_eq!(pair.1.time_derivative_at_on_side(0, time, 1, side), None);
        }
    }
}
